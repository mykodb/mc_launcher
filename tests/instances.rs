//! 实例生命周期的集成测试：建 → 读 → 改 → 克隆 → 收养 → 删。
//!
//! 全程只碰临时目录，不联网、不碰真实数据目录。

mod common;

use common::TempDir;
use mc_launcher::core::instance::{self, CreateOptions, Edits, LoaderKind};

fn options(memory_mb: Option<u32>) -> CreateOptions {
    CreateOptions {
        memory_mb,
        java_path: None,
        java_major: None,
        loader: LoaderKind::None,
        loader_version: None,
    }
}

#[test]
fn create_then_read_back() {
    let temp = TempDir::new("instance-roundtrip");
    let paths = temp.paths();
    paths.ensure().expect("paths");

    let created =
        instance::create(&paths, "测试实例", "26.3", options(Some(4096))).expect("create");
    assert_eq!(created.name, "测试实例");
    assert_eq!(created.version, "26.3");
    assert_eq!(created.memory_mb, Some(4096));

    let loaded = instance::find(&paths, "测试实例").expect("find");
    assert_eq!(loaded.name, created.name);
    assert_eq!(loaded.version, "26.3");
    assert_eq!(loaded.memory_mb, Some(4096));
    assert!(loaded.created > 0, "created timestamp should be set");

    let entries = instance::list(&paths).expect("list");
    assert_eq!(entries.len(), 1);
    assert!(!entries[0].is_legacy());
    assert_eq!(entries[0].version(), "26.3");
    assert_eq!(entries[0].name, "测试实例");

    assert!(instance::name_taken(&paths, "测试实例").expect("name_taken"));
    assert!(!instance::name_taken(&paths, "另一个").expect("name_taken"));
}

#[test]
fn duplicate_and_invalid_names_are_rejected() {
    let temp = TempDir::new("instance-names");
    let paths = temp.paths();
    paths.ensure().expect("paths");
    instance::create(&paths, "dup", "26.3", options(None)).expect("first create");

    let duplicate = instance::create(&paths, "dup", "26.3", options(None));
    assert!(duplicate.is_err(), "same name must be rejected");

    for bad in [
        "", " ", "..", ".hidden", "a/b", "a\\b", "con", "COM1", "LPT9", "x:y",
    ] {
        let result = instance::create(&paths, bad, "26.3", options(None));
        assert!(result.is_err(), "name {bad:?} must be rejected");
    }

    let empty_version = instance::create(&paths, "noversion", "  ", options(None));
    assert!(empty_version.is_err(), "blank version must be rejected");
}

#[test]
fn edit_only_touches_given_fields() {
    let temp = TempDir::new("instance-edit");
    let paths = temp.paths();
    paths.ensure().expect("paths");
    instance::create(&paths, "edit", "26.3", options(Some(2048))).expect("create");

    let edits = Edits {
        memory_mb: Some(Some(6144)),
        memory_min_mb: Some(Some(1024)),
        extra_jvm_args: Some(Some(vec!["-XX:+UseG1GC".to_owned()])),
        width: Some(Some(1280)),
        height: Some(Some(720)),
        ..Edits::default()
    };
    let edited = instance::edit(&paths, "edit", &edits).expect("edit");
    assert_eq!(edited.memory_mb, Some(6144));
    assert_eq!(edited.memory_min_mb, Some(1024));
    assert_eq!(
        edited.extra_jvm_args.as_deref(),
        Some(&["-XX:+UseG1GC".to_owned()][..])
    );
    assert_eq!(edited.width, Some(1280));
    assert_eq!(edited.height, Some(720));
    // 没给的字段保持原样。
    assert_eq!(edited.version, "26.3");
    assert_eq!(edited.loader, LoaderKind::None);

    // 显式清空（Some(None)）也要能落盘。
    let clear = Edits {
        java_path: Some(None),
        memory_min_mb: Some(None),
        ..Edits::default()
    };
    let cleared = instance::edit(&paths, "edit", &clear).expect("clear");
    assert_eq!(cleared.java_path, None);
    assert_eq!(cleared.memory_min_mb, None);
    assert_eq!(
        cleared.memory_mb,
        Some(6144),
        "clearing one field must not touch another"
    );
}

#[test]
fn resolve_merges_global_config() {
    let temp = TempDir::new("instance-resolve");
    let paths = temp.paths();
    paths.ensure().expect("paths");
    instance::create(&paths, "resolve", "26.3", options(Some(8192))).expect("create");

    let config = mc_launcher::Config {
        extra_jvm_args: vec!["-Dglobal=1".to_owned()],
        ..Default::default()
    };

    let instance = instance::find(&paths, "resolve").expect("find");
    let dir = instance.dir(&paths);
    let resolved = instance.resolve(&config, &dir);
    assert_eq!(resolved.version, "26.3");
    assert_eq!(resolved.memory_mb, Some(8192));
    assert_eq!(resolved.extra_jvm_args, vec!["-Dglobal=1".to_owned()]);

    // 实例自己加了 JVM 参数时，全局的仍然在，顺序是全局在前。
    let edits = Edits {
        extra_jvm_args: Some(Some(vec!["-Dinstance=1".to_owned()])),
        ..Edits::default()
    };
    instance::edit(&paths, "resolve", &edits).expect("edit");
    let instance = instance::find(&paths, "resolve").expect("find");
    let dir = instance.dir(&paths);
    let resolved = instance.resolve(&config, &dir);
    assert_eq!(
        resolved.extra_jvm_args,
        vec!["-Dglobal=1".to_owned(), "-Dinstance=1".to_owned()]
    );
}

#[test]
fn clone_is_independent_of_the_source() {
    let temp = TempDir::new("instance-clone");
    let paths = temp.paths();
    paths.ensure().expect("paths");
    instance::create(&paths, "source", "26.3", options(Some(2048))).expect("create");

    let cloned = instance::clone(&paths, "source", "copy", false).expect("clone");
    assert_eq!(cloned.name, "copy");
    assert_eq!(cloned.version, "26.3");
    assert_eq!(cloned.memory_mb, Some(2048));

    let edits = Edits {
        memory_mb: Some(Some(4096)),
        ..Edits::default()
    };
    instance::edit(&paths, "copy", &edits).expect("edit clone");

    let source = instance::find(&paths, "source").expect("source");
    let copy = instance::find(&paths, "copy").expect("copy");
    assert_eq!(
        source.memory_mb,
        Some(2048),
        "editing the clone must not change the source"
    );
    assert_eq!(copy.memory_mb, Some(4096));

    let names: Vec<String> = instance::list(&paths)
        .expect("list")
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    assert!(names.contains(&"source".to_owned()));
    assert!(names.contains(&"copy".to_owned()));
}

#[test]
fn adopt_registers_a_bare_directory() {
    let temp = TempDir::new("instance-adopt");
    let paths = temp.paths();
    paths.ensure().expect("paths");

    // 模拟一个从别处抄来的裸版本目录：只有游戏文件，没有 mc_launcher.toml。
    let dir = paths.instances_dir().join("legacy");
    std::fs::create_dir_all(dir.join("saves")).expect("bare dir");
    std::fs::write(dir.join("options.txt"), "fov:0.5\n").expect("options");

    let entries = instance::list(&paths).expect("list before adopt");
    assert_eq!(entries.len(), 1);
    assert!(entries[0].is_legacy(), "bare dir should show up as legacy");

    let adopted = instance::adopt(&paths, "legacy", Some("1.12.2")).expect("adopt");
    assert_eq!(adopted.version, "1.12.2");
    assert_eq!(adopted.loader, LoaderKind::None);
    assert!(instance::find(&paths, "legacy").is_ok());
    // 收养不搬数据，原有文件还在。
    assert!(dir.join("options.txt").is_file());
    assert!(dir.join("saves").is_dir());

    // 再收养一次要报错。
    assert!(instance::adopt(&paths, "legacy", Some("1.12.2")).is_err());
}

#[test]
fn remove_deletes_only_the_instance() {
    let temp = TempDir::new("instance-remove");
    let paths = temp.paths();
    paths.ensure().expect("paths");
    instance::create(&paths, "keep", "26.3", options(None)).expect("keep");
    instance::create(&paths, "drop", "1.12.2", options(None)).expect("drop");
    std::fs::write(paths.instances_dir().join("drop").join("level.dat"), b"x").expect("data");

    instance::remove(&paths, "drop").expect("remove");
    assert!(!paths.instances_dir().join("drop").exists());
    assert!(instance::find(&paths, "drop").is_err());
    assert!(instance::find(&paths, "keep").is_ok());
    assert_eq!(instance::list(&paths).expect("list").len(), 1);

    assert!(
        instance::remove(&paths, "drop").is_err(),
        "removing twice must fail"
    );
    assert!(
        instance::remove(&paths, "..").is_err(),
        "path traversal must be rejected"
    );
}

#[test]
fn record_launch_updates_play_time() {
    let temp = TempDir::new("instance-playtime");
    let paths = temp.paths();
    paths.ensure().expect("paths");
    instance::create(&paths, "played", "26.3", options(None)).expect("create");

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs();

    // 启动瞬间记一次：playtime 基本不动，last_played 被写上。
    instance::record_launch(&paths, "played", now).expect("record start");
    let started = instance::find(&paths, "played").expect("find");
    assert!(
        started.last_played.is_some(),
        "last_played should be filled in"
    );
    assert!(
        started.playtime_secs <= 2,
        "a fresh launch adds no measurable play time"
    );

    // 用 100 秒前的启动时间再记一次，等价于"这局玩了 100 秒"。
    instance::record_launch(&paths, "played", now - 100).expect("record finish");
    let finished = instance::find(&paths, "played").expect("find");
    assert!(
        finished.playtime_secs >= 100,
        "play time should include the 100s session, got {}",
        finished.playtime_secs
    );
}
