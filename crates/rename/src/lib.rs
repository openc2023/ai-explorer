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

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut temps: Vec<PathBuf> = Vec::with_capacity(total);
    for (index, op) in plan.ops.iter().enumerate() {
        if cancel.is_cancelled() {
            rollback_temps(plan, &temps);
            return Err("cancelled".into());
        }
        let temp = temp_path(op.from.parent().unwrap_or(Path::new(".")), nanos, index);
        if let Err(e) = fs::rename(&op.from, &temp) {
            rollback_temps(plan, &temps);
            return Err(format!("重命名失败（{}）：{e}", op.from.display()));
        }
        temps.push(temp);
    }

    let mut applied = 0usize;
    for (index, op) in plan.ops.iter().enumerate() {
        if cancel.is_cancelled() {
            rollback_all(plan, &temps, applied);
            return Err("cancelled".into());
        }
        if let Err(e) = fs::rename(&temps[index], &op.to) {
            rollback_all(plan, &temps, applied);
            return Err(format!("提交新文件名失败（{}）：{e}", op.new_name));
        }
        applied += 1;
        progress(applied as u64, total as u64);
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

fn rollback_temps(plan: &Plan, temps: &[PathBuf]) {
    for (index, temp) in temps.iter().enumerate().rev() {
        let _ = fs::rename(temp, &plan.ops[index].from);
    }
}

fn rollback_all(plan: &Plan, temps: &[PathBuf], applied: usize) {
    // 已经换成最终名的先改回原名，再把剩余临时名改回原名。
    for index in (0..applied).rev() {
        let _ = fs::rename(&plan.ops[index].to, &plan.ops[index].from);
    }
    for index in (applied..temps.len()).rev() {
        let _ = fs::rename(&temps[index], &plan.ops[index].from);
    }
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
