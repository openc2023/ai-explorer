//! 插件宿主的行为测试。
//!
//! 示例插件用 Node.js 写（本机有 node），因此测试会真实启动子进程：
//! 验证发现、权限、超时、崩溃、禁用持久化。没有 node 时跳过。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use plugin::{PluginError, PluginHost, PluginStatus};

fn node_available() -> bool {
    Command::new("node")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("plugins")
}

fn scratch(tag: &str) -> PathBuf {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = base.join(format!("plugin-{tag}-{nanos}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap().flatten() {
        let src = entry.path();
        let dst = to.join(entry.file_name());
        if src.is_dir() {
            copy_dir(&src, &dst);
        } else {
            fs::copy(&src, &dst).unwrap();
        }
    }
}

fn stage(tag: &str) -> (PluginHost, PathBuf, PathBuf) {
    let dir = scratch(tag);
    let root = dir.join("plugins");
    let scope = dir.join("scope");
    copy_dir(&fixtures(), &root);
    fs::create_dir_all(&scope).unwrap();
    let host = PluginHost::discover(&root, &scope).unwrap();
    (host, scope, root)
}

#[test]
fn discover_lists_all_fixtures() {
    if !node_available() {
        eprintln!("没有 node，跳过");
        return;
    }
    let (host, _scope, _root) = stage("discover");
    let list = host.list();
    let ids: Vec<&str> = list.iter().map(|p| p.id.as_str()).collect();

    assert_eq!(list.len(), 5, "应发现 5 个示例插件，实际 {ids:?}");
    for id in ["wordcount", "hang", "crash", "noperm", "oldapi"] {
        assert!(ids.contains(&id), "缺少插件 {id}");
    }

    let old = list.iter().find(|p| p.id == "oldapi").unwrap();
    assert_eq!(old.status, PluginStatus::Incompatible(99));
    let wc = list.iter().find(|p| p.id == "wordcount").unwrap();
    assert_eq!(wc.status, PluginStatus::Enabled);
    assert_eq!(wc.commands, vec!["count".to_string()]);
}

#[test]
fn wordcount_returns_real_stats() {
    if !node_available() {
        eprintln!("没有 node，跳过");
        return;
    }
    let (host, scope, _root) = stage("wordcount");
    let file = scope.join("a.txt");
    fs::write(&file, "hello world\nsecond line\n").unwrap();

    let result = host.invoke("wordcount", "count", Some(&file)).unwrap();
    assert_eq!(result["words"], 4, "结果：{result}");
    assert_eq!(result["lines"], 3, "结果：{result}");
    assert!(result["chars"].as_u64().unwrap() > 0);
}

#[test]
fn denies_when_permission_not_declared() {
    if !node_available() {
        eprintln!("没有 node，跳过");
        return;
    }
    let (host, scope, _root) = stage("noperm");
    let file = scope.join("a.txt");
    fs::write(&file, "x").unwrap();

    let err = host.invoke("noperm", "count", Some(&file)).unwrap_err();
    assert!(
        matches!(err, PluginError::PermissionDenied(_)),
        "实际：{err:?}"
    );
}

#[test]
fn denies_path_outside_scope() {
    if !node_available() {
        eprintln!("没有 node，跳过");
        return;
    }
    let (host, scope, _root) = stage("outside");
    let outside = scope.parent().unwrap().join("outside.txt");
    fs::write(&outside, "x").unwrap();

    let err = host
        .invoke("wordcount", "count", Some(&outside))
        .unwrap_err();
    assert!(
        matches!(err, PluginError::PermissionDenied(_)),
        "实际：{err:?}"
    );
}

#[test]
fn timeout_kills_hanging_plugin() {
    if !node_available() {
        eprintln!("没有 node，跳过");
        return;
    }
    let (host, _scope, _root) = stage("timeout");

    let started = Instant::now();
    let err = host
        .invoke_with_timeout("hang", "spin", None, Duration::from_millis(250))
        .unwrap_err();
    let elapsed = started.elapsed();

    assert!(matches!(err, PluginError::Timeout { .. }), "实际：{err:?}");
    assert!(
        elapsed < Duration::from_secs(3),
        "超时后应快速返回，实际 {elapsed:?}"
    );
}

#[test]
fn crash_is_isolated_and_reported() {
    if !node_available() {
        eprintln!("没有 node，跳过");
        return;
    }
    let (host, scope, _root) = stage("crash");

    let err = host.invoke("crash", "boom", None).unwrap_err();
    match err {
        PluginError::Crashed { code, .. } => assert_eq!(code, Some(3)),
        other => panic!("应报告 Crashed，实际：{other:?}"),
    }

    // 崩溃不影响其它插件。
    let file = scope.join("a.txt");
    fs::write(&file, "still works").unwrap();
    let ok = host.invoke("wordcount", "count", Some(&file)).unwrap();
    assert_eq!(ok["words"], 2);
}

#[test]
fn disable_and_enable_persist() {
    if !node_available() {
        eprintln!("没有 node，跳过");
        return;
    }
    let (mut host, _scope, root) = stage("disable");

    host.set_enabled("wordcount", false).unwrap();
    let err = host.invoke("wordcount", "count", None).unwrap_err();
    assert!(matches!(err, PluginError::Disabled(_)), "实际：{err:?}");

    assert!(
        root.join("disabled.json").exists(),
        "禁用状态应写入 disabled.json"
    );

    // 重新发现后仍然是禁用状态。
    let reloaded = PluginHost::discover(&root, root.parent().unwrap().join("scope")).unwrap();
    let wc = reloaded
        .list()
        .into_iter()
        .find(|p| p.id == "wordcount")
        .unwrap();
    assert_eq!(wc.status, PluginStatus::Disabled);

    host.set_enabled("wordcount", true).unwrap();
    let err = host.invoke("wordcount", "count", None).unwrap();
    assert!(err.is_object() || err.is_null(), "启用后应可调用");
}

#[test]
fn unknown_command_is_rejected_before_spawn() {
    if !node_available() {
        eprintln!("没有 node，跳过");
        return;
    }
    let (host, _scope, _root) = stage("unknown");
    let err = host.invoke("wordcount", "nope", None).unwrap_err();
    assert!(
        matches!(err, PluginError::UnknownCommand(_)),
        "实际：{err:?}"
    );
}

#[test]
fn incompatible_plugin_cannot_be_invoked() {
    if !node_available() {
        eprintln!("没有 node，跳过");
        return;
    }
    let (host, _scope, _root) = stage("oldapi");
    let err = host.invoke("oldapi", "hello", None).unwrap_err();
    assert!(
        matches!(err, PluginError::Incompatible { api: 99, .. }),
        "实际：{err:?}"
    );
}

#[test]
fn unknown_plugin_is_not_found() {
    let (host, _scope, _root) = stage("missing");
    let err = host.invoke("ghost", "x", None).unwrap_err();
    assert!(matches!(err, PluginError::NotFound(_)), "实际：{err:?}");
}

#[test]
fn preview_contribution_routes_extension_to_plugin_command() {
    if !node_available() {
        eprintln!("没有 node，跳过");
        return;
    }
    let dir = scratch("preview");
    let root = dir.join("plugins");
    let scope = dir.join("scope");
    let plugin_dir = root.join("previewer");
    fs::create_dir_all(&plugin_dir).unwrap();
    fs::create_dir_all(&scope).unwrap();
    fs::write(
        plugin_dir.join("manifest.json"),
        r#"{
          "id": "previewer",
          "name": "Previewer",
          "api_version": 1,
          "runtime": "external-process",
          "entry": "main.js",
          "command": "node",
          "args": ["main.js"],
          "permissions": ["filesystem.read"],
          "contributes": {
            "commands": [{"id": "preview", "title": "Preview"}],
            "previews": [{"extensions": [".glb"], "command": "preview"}]
          }
        }"#,
    )
    .unwrap();
    fs::write(
        plugin_dir.join("main.js"),
        r#"let raw="";process.stdin.setEncoding("utf8");
process.stdin.on("data",c=>raw+=c);
process.stdin.on("end",()=>{const req=JSON.parse(raw);
process.stdout.write(JSON.stringify({ok:true,result:{text:"GLB summary for "+(req.params.path||"")}})+"\n");});"#,
    )
    .unwrap();
    let host = PluginHost::discover(&root, &scope).unwrap();
    assert_eq!(
        host.preview_provider("glb"),
        Some(("previewer".to_string(), "preview".to_string()))
    );

    let model = scope.join("scene.glb");
    fs::write(&model, b"glTF").unwrap();
    let value = host
        .invoke("previewer", "preview", Some(&model))
        .expect("invoke preview");
    assert!(value
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .contains("GLB summary"));
    let _ = fs::remove_dir_all(&dir);
}
