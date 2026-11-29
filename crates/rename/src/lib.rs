//! 批量重命名引擎。
//!
//! 规则由 UI 传入：模板（`{name}` / `{ext}` / `{n}`）、编号起点/步长/位数、
//! 查找替换、大小写、是否保留扩展名。
//!
//! 执行采用两阶段：先全部改成同目录下的唯一临时名，再改成最终名。这样
//! `a.txt ↔ b.txt` 这类交换不会互相覆盖；中途失败会尽量把临时名改回原名。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use task::Cancel;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaseMode {
    Keep,
    Lower,
    Upper,
}

#[derive(Debug, Clone)]
pub struct Rule {
    pub template: String,
    pub start: u64,
    pub step: u64,
    pub width: usize,
    pub find: Option<String>,
    pub replace: String,
    pub case: CaseMode,
    pub keep_ext: bool,
}

impl Default for Rule {
    fn default() -> Self {
        Self {
            template: "{name}".to_string(),
            start: 1,
            step: 1,
            width: 3,
            find: None,
            replace: String::new(),
            case: CaseMode::Keep,
            keep_ext: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Item {
    pub path: PathBuf,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Op {
    pub from: PathBuf,
    pub to: PathBuf,
    pub old_name: String,
    pub new_name: String,
}

#[derive(Debug, Clone, Default)]
pub struct Plan {
    pub ops: Vec<Op>,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }
}

/// 生成重命名计划；任何冲突/非法名直接报错，不产生部分计划。
pub fn plan(items: &[Item], rule: &Rule) -> Result<Plan, String> {
    let template = rule.template.trim();
    if template.is_empty() {
        return Err("命名模板不能为空".into());
    }

    let mut ops = Vec::new();
    let mut new_names: HashSet<String> = HashSet::new();
    let sources: HashSet<String> = items
        .iter()
        .map(|i| normalize_path(&i.path))
        .collect();

    for (index, item) in items.iter().enumerate() {
        let (stem, ext) = split_ext(&item.name);
        let mut stem = stem.to_string();
        if let Some(find) = rule.find.as_deref() {
            if !find.is_empty() {
                stem = stem.replace(find, &rule.replace);
            }
        }
        stem = match rule.case {
            CaseMode::Keep => stem,
            CaseMode::Lower => stem.to_lowercase(),
            CaseMode::Upper => stem.to_uppercase(),
        };

        let number = rule.start + (index as u64) * rule.step.max(1);
        let mut new_name = template
            .replace("{name}", &stem)
            .replace("{ext}", &ext)
            .replace("{n}", &format!("{:0width$}", number, width = rule.width));

        if rule.keep_ext && !template.contains("{ext}") {
            new_name.push_str(&ext);
        }

        validate_name(&new_name)?;

        if new_name == item.name {
            continue;
        }

        let target = item.path.with_file_name(&new_name);
        if !new_names.insert(new_name.to_lowercase()) {
            return Err(format!("批量内出现重名：{new_name}"));
        }

        if target.exists() && !sources.contains(&normalize_path(&target)) {
            return Err(format!("目标已存在：{}", target.display()));
        }

        ops.push(Op {
            from: item.path.clone(),
            to: target,
            old_name: item.name.clone(),
            new_name,
        });
    }

    Ok(Plan { ops })
}

/// 执行计划。失败或取消时尽量回滚到原文件名。
/// 执行计划。只有“源名正被别的项当作目标名”的文件（互换、循环改名）才先挪到临时名，
/// 其余一次改到位：既保证交换正确，又避免对每个文件都做两次改名（5000 项时临时名的
/// 8.3 短名冲突会让 NTFS 越改越慢）。任何一步失败，按已完成步骤逆序回滚。
pub fn apply(
    plan: &Plan,
    cancel: &Cancel,
    mut progress: impl FnMut(u64, u64),
) -> Result<(), String> {
    let total = plan.ops.len();
    if total == 0 {
        return Ok(());
    }
    if cancel.is_cancelled() {
        return Err("cancelled".into());
    }
    let key = |p: &Path| p.to_string_lossy().to_lowercase();
    let targets: std::collections::HashMap<String, usize> = plan
        .ops
        .iter()
        .enumerate()
        .map(|(i, op)| (key(&op.to), i))
        .collect();
    // 源名被“别的项”当作目标 → 必须先腾出位置。
    let vacate: Vec<bool> = plan
        .ops
        .iter()
        .enumerate()
        .map(|(i, op)| targets.get(&key(&op.from)).is_some_and(|&j| j != i))
        .collect();

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut done: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(total + 8);
    let step = |from: &Path, to: &Path, done: &mut Vec<(PathBuf, PathBuf)>| -> Result<(), String> {
        fs::rename(from, to).map_err(|e| format!("重命名失败（{}）：{e}", from.display()))?;
        done.push((from.to_path_buf(), to.to_path_buf()));
        Ok(())
    };
    let fail = |done: &[(PathBuf, PathBuf)], e: String| -> Result<(), String> {
        for (from, to) in done.iter().rev() {
            let _ = fs::rename(to, from);
        }
        Err(e)
    };

    // 1) 需要腾位的先挪到临时名
    let mut temps: Vec<Option<PathBuf>> = vec![None; total];
    for (i, op) in plan.ops.iter().enumerate() {
        if !vacate[i] {
            continue;
        }
        if cancel.is_cancelled() {
            return fail(&done, "cancelled".into());
        }
        let temp = temp_path(op.from.parent().unwrap_or(Path::new(".")), nanos, i);
        if let Err(e) = step(&op.from, &temp, &mut done) {
            return fail(&done, e);
        }
        temps[i] = Some(temp);
    }
    // 2) 其余直接改到位，再把临时名提交为最终名
    let mut applied = 0u64;
    for pass_temp in [false, true] {
        for (i, op) in plan.ops.iter().enumerate() {
            if vacate[i] != pass_temp {
                continue;
            }
            if cancel.is_cancelled() {
                return fail(&done, "cancelled".into());
            }
            let from = temps[i].clone().unwrap_or_else(|| op.from.clone());
            if let Err(e) = step(&from, &op.to, &mut done) {
                return fail(&done, format!("提交新文件名失败（{}）：{e}", op.new_name));
            }
            applied += 1;
            progress(applied, total as u64);
        }
    }
    Ok(())
}

/// 撤销一次成功的重命名：把每个新名字改回旧名字。
pub fn apply_reverse(plan: &Plan, cancel: &Cancel) -> Result<(), String> {
    let reverse = Plan {
        ops: plan
            .ops
            .iter()
            .map(|op| Op {
                from: op.to.clone(),
                to: op.from.clone(),
                old_name: op.new_name.clone(),
                new_name: op.old_name.clone(),
            })
            .collect(),
    };
    apply(&reverse, cancel, |_, _| {})
}

fn temp_path(dir: &Path, nanos: u128, index: usize) -> PathBuf {
    dir.join(format!(".ae-rn-{nanos}-{index}"))
}



/// 拆分扩展名：`.gitignore` 视为无扩展名，`a.tar.gz` 的 stem 是 `a.tar`。
fn split_ext(name: &str) -> (&str, String) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], name[i..].to_string()),
        _ => (name, String::new()),
    }
}

fn validate_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("新文件名为空".into());
    }
    if name == "." || name == ".." {
        return Err("新文件名非法".into());
    }
    if name.chars().any(|c| {
        matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            || (c as u32) < 0x20
    }) {
        return Err(format!("新文件名包含非法字符：{name}"));
    }
    if name.ends_with(' ') || name.ends_with('.') {
        return Err(format!("新文件名不能以空格或点结尾：{name}"));
    }
    if name.chars().count() > 240 {
        return Err("新文件名过长".into());
    }
    let base = name.split('.').next().unwrap_or(name).to_uppercase();
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
        "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if RESERVED.contains(&base.as_str()) {
        return Err(format!("新文件名是系统保留名：{name}"));
    }
    Ok(())
}

fn normalize_path(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    fn scratch(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ae-rename-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn items(dir: &Path, names: &[&str]) -> Vec<Item> {
        names
            .iter()
            .map(|name| {
                fs::write(dir.join(name), name.as_bytes()).unwrap();
                Item {
                    path: dir.join(name),
                    name: name.to_string(),
                }
            })
            .collect()
    }

    #[test]
    fn numbering_template_keeps_extension() {
        let dir = scratch("number");
        let items = items(&dir, &["a.txt", "b.txt", "c.txt"]);
        let rule = Rule {
            template: "照片_{n}".into(),
            width: 3,
            ..Rule::default()
        };
        let plan = plan(&items, &rule).unwrap();
        let names: Vec<&str> = plan.ops.iter().map(|o| o.new_name.as_str()).collect();
        assert_eq!(names, vec!["照片_001.txt", "照片_002.txt", "照片_003.txt"]);

        apply(&plan, &Cancel::new(), |_, _| {}).unwrap();
        assert!(dir.join("照片_001.txt").exists());
        assert!(!dir.join("a.txt").exists());

        apply_reverse(&plan, &Cancel::new()).unwrap();
        assert!(dir.join("a.txt").exists());
        assert!(!dir.join("照片_001.txt").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn find_replace_and_case_apply_to_stem_only() {
        let dir = scratch("case");
        let items = items(&dir, &["Report A.TXT", "Report B.TXT"]);
        let rule = Rule {
            template: "{name}".into(),
            find: Some("Report".into()),
            replace: "doc".into(),
            case: CaseMode::Lower,
            ..Rule::default()
        };
        let plan = plan(&items, &rule).unwrap();
        assert_eq!(plan.ops[0].new_name, "doc a.TXT");
        assert_eq!(plan.ops[1].new_name, "doc b.TXT");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn duplicate_and_invalid_names_are_rejected() {
        let dir = scratch("bad");
        let items = items(&dir, &["a.txt", "b.txt"]);
        let same = Rule {
            template: "same".into(),
            ..Rule::default()
        };
        assert!(plan(&items, &same).unwrap_err().contains("重名"));

        let invalid = Rule {
            template: "a/b".into(),
            ..Rule::default()
        };
        assert!(plan(&items, &invalid).unwrap_err().contains("非法字符"));

        let reserved = Rule {
            template: "CON".into(),
            ..Rule::default()
        };
        assert!(plan(&items, &reserved).unwrap_err().contains("保留名"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn existing_unrelated_target_is_rejected() {
        let dir = scratch("conflict");
        let items = items(&dir, &["a.txt"]);
        fs::write(dir.join("b.txt"), b"occupied").unwrap();
        let rule = Rule {
            template: "b".into(),
            ..Rule::default()
        };
        let err = plan(&items, &rule).unwrap_err();
        assert!(err.contains("目标已存在"), "实际：{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn swap_is_applied_with_two_phase() {
        let dir = scratch("swap");
        fs::write(dir.join("a.txt"), b"A").unwrap();
        fs::write(dir.join("b.txt"), b"B").unwrap();
        let plan = Plan {
            ops: vec![
                Op {
                    from: dir.join("a.txt"),
                    to: dir.join("b.txt"),
                    old_name: "a.txt".into(),
                    new_name: "b.txt".into(),
                },
                Op {
                    from: dir.join("b.txt"),
                    to: dir.join("a.txt"),
                    old_name: "b.txt".into(),
                    new_name: "a.txt".into(),
                },
            ],
        };
        apply(&plan, &Cancel::new(), |_, _| {}).unwrap();
        assert_eq!(fs::read(dir.join("a.txt")).unwrap(), b"B");
        assert_eq!(fs::read(dir.join("b.txt")).unwrap(), b"A");
        apply_reverse(&plan, &Cancel::new()).unwrap();
        assert_eq!(fs::read(dir.join("a.txt")).unwrap(), b"A");
        assert_eq!(fs::read(dir.join("b.txt")).unwrap(), b"B");
        let _ = fs::remove_dir_all(&dir);
    }

    fn op(dir: &Path, from: &str, to: &str) -> Op {
        Op {
            from: dir.join(from),
            to: dir.join(to),
            old_name: from.into(),
            new_name: to.into(),
        }
    }

    #[test]
    fn three_way_cycle_and_plain_renames_mix() {
        let dir = scratch("cycle");
        for (n, c) in [("a", "A"), ("b", "B"), ("c", "C"), ("x", "X")] {
            fs::write(dir.join(n), c).unwrap();
        }
        let plan = Plan {
            ops: vec![op(&dir, "a", "b"), op(&dir, "b", "c"), op(&dir, "c", "a"), op(&dir, "x", "y")],
        };
        apply(&plan, &Cancel::new(), |_, _| {}).unwrap();
        assert_eq!(fs::read(dir.join("b")).unwrap(), b"A");
        assert_eq!(fs::read(dir.join("c")).unwrap(), b"B");
        assert_eq!(fs::read(dir.join("a")).unwrap(), b"C");
        assert_eq!(fs::read(dir.join("y")).unwrap(), b"X");
        assert!(!dir.join("x").exists());
        let leftovers = fs::read_dir(&dir).unwrap().filter(|e| {
            e.as_ref().unwrap().file_name().to_string_lossy().starts_with(".ae-rn-")
        });
        assert_eq!(leftovers.count(), 0, "不应残留临时名");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn failure_midway_rolls_back_everything() {
        let dir = scratch("rollback");
        for n in ["a", "b", "c"] {
            fs::write(dir.join(n), n).unwrap();
        }
        // 第 3 项的源不存在 → 执行到它时失败，前面已改的必须全部还原
        let plan = Plan {
            ops: vec![op(&dir, "a", "a2"), op(&dir, "b", "b2"), op(&dir, "missing", "m2"), op(&dir, "c", "c2")],
        };
        assert!(apply(&plan, &Cancel::new(), |_, _| {}).is_err());
        for n in ["a", "b", "c"] {
            assert_eq!(fs::read(dir.join(n)).unwrap(), n.as_bytes(), "{n} 应已还原");
        }
        for n in ["a2", "b2", "c2"] {
            assert!(!dir.join(n).exists());
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancelled_before_start_keeps_names() {
        let dir = scratch("cancel");
        let items = items(&dir, &["a.txt"]);
        let plan = plan(
            &items,
            &Rule {
                template: "x".into(),
                ..Rule::default()
            },
        )
        .unwrap();
        let cancel = Cancel::new();
        cancel.cancel();
        assert_eq!(apply(&plan, &cancel, |_, _| {}).unwrap_err(), "cancelled");
        assert!(dir.join("a.txt").exists());
        assert!(!dir.join("x.txt").exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
