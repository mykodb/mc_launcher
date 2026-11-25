//! 启动参数拼装的集成测试：直接用官方 version json fixture 跑 `build_plan`。
//!
//! `build_plan` 是纯函数（不联网、不读磁盘），所以这里能稳定断言参数表。

mod common;

use std::path::PathBuf;

use common::{TempDir, expect_pair, fixture, position_of};
use mc_launcher::core::launch::{PlanInput, build_plan};
use mc_launcher::{Platform, VersionJson};

fn linux() -> Platform {
    Platform::detect("linux", "x86_64").expect("linux platform")
}

fn plan_for(
    paths: &mc_launcher::Paths,
    json: &VersionJson,
    memory_mb: Option<u32>,
    memory_min_mb: Option<u32>,
    extra_jvm: &[String],
    resolution: Option<(u32, u32)>,
) -> mc_launcher::LaunchPlan {
    build_plan(
        PlanInput {
            paths,
            platform: linux(),
            java: PathBuf::from("/usr/lib/jvm/java-25-openjdk/bin/java"),
            username: "Steve",
            account: None,
            memory_mb,
            memory_min_mb,
            wrapper: vec!["gamemoderun".to_owned()],
            extra_jvm_args: extra_jvm,
            extra_game_args: &[],
            env: &[],
            working_dir: None,
            log_file: None,
            resolution,
        },
        json,
        None,
    )
    .expect("build plan")
}

#[test]
fn legacy_arguments_are_expanded_for_1_12_2() {
    let temp = TempDir::new("plan-legacy");
    let paths = temp.paths();
    let json = fixture("1.12.2");
    let plan = plan_for(&paths, &json, Some(4096), None, &[], None);
    let args = &plan.args;

    // JVM 侧：堆大小 + 旧格式自己补的 library path。
    assert!(args.contains(&"-Xmx4096M".to_owned()));
    assert!(
        !args.iter().any(|arg| arg == "-Xms4096M"),
        "no -Xms unless asked"
    );
    assert!(
        args.iter()
            .any(|arg| arg.starts_with("-Djava.library.path=")),
        "legacy plan should add -Djava.library.path, got {args:?}"
    );
    // classpath 在旧格式里是启动器自己补的。
    let cp_index = position_of(args, "-cp").expect("-cp");
    let classpath = &args[cp_index + 1];
    assert!(
        classpath.contains("1.12.2.jar"),
        "classpath should include the client jar: {classpath}"
    );
    assert!(
        classpath.contains("libraries"),
        "classpath should include libraries: {classpath}"
    );
    assert!(
        classpath.split(':').count() > 5,
        "1.12.2 classpath should have many entries"
    );

    // 主类 + 游戏参数。
    assert!(
        args.iter()
            .any(|arg| arg == "net.minecraft.client.main.Main")
    );
    expect_pair(args, "--username", "Steve");
    expect_pair(args, "--version", "1.12.2");
    expect_pair(args, "--assetIndex", "1.12");
    expect_pair(
        args,
        "--gameDir",
        &paths.instances_dir().join("1.12.2").to_string_lossy(),
    );
    expect_pair(args, "--assetsDir", &paths.assets_dir().to_string_lossy());
    expect_pair(args, "--accessToken", "0");
    // 1.12.2 的 minecraftArguments 里没有分辨率占位符，老版本靠 options.txt，
    // 所以这里不该凭空多出 --width/--height。
    assert!(
        !position_of(args, "--width").is_some(),
        "1.12.2 gets no --width argument"
    );
}

#[test]
fn modern_arguments_respect_rules_and_overrides() {
    let temp = TempDir::new("plan-modern");
    let paths = temp.paths();
    let json = fixture("26.3");
    let extra = vec!["-XX:+UseG1GC".to_owned()];
    let plan = plan_for(
        &paths,
        &json,
        Some(8192),
        Some(1024),
        &extra,
        Some((1280, 720)),
    );
    let args = &plan.args;

    assert!(args.contains(&"-Xms1024M".to_owned()));
    assert!(args.contains(&"-Xmx8192M".to_owned()));
    assert!(args.contains(&"-XX:+UseG1GC".to_owned()));
    // 每个 JVM 参数只出现一次，不能重复拼。
    assert_eq!(
        args.iter().filter(|arg| *arg == "-XX:+UseG1GC").count(),
        1,
        "extra jvm arg duplicated"
    );
    // 新格式的 json 自带 -cp，启动器不该再补。
    assert_eq!(
        args.iter().filter(|arg| *arg == "-cp").count(),
        1,
        "classpath flag should appear exactly once"
    );

    assert!(
        args.iter()
            .any(|arg| arg == "net.minecraft.client.main.Main")
    );
    expect_pair(args, "--username", "Steve");
    expect_pair(args, "--version", "26.3");
    expect_pair(args, "--assetIndex", "34");
    // 设了分辨率就打开 has_custom_resolution 特性，现代 json 才会带这两个参数。
    expect_pair(args, "--width", "1280");
    expect_pair(args, "--height", "720");
    expect_pair(
        args,
        "--gameDir",
        &paths.instances_dir().join("26.3").to_string_lossy(),
    );
    // 离线启动的 token / clientId / xuid。
    expect_pair(args, "--accessToken", "0");
    expect_pair(args, "--clientId", "0");
    expect_pair(args, "--xuid", "0");
}

#[test]
fn wrapper_and_paths_are_wired_through() {
    let temp = TempDir::new("plan-paths");
    let paths = temp.paths();
    let json = fixture("26.3");
    let custom_dir = temp.path().join("custom-game-dir");
    let custom_log = temp.path().join("custom.log");
    let plan = build_plan(
        PlanInput {
            paths: &paths,
            platform: linux(),
            java: PathBuf::from("/opt/jdk/bin/java"),
            username: "Alex",
            account: None,
            memory_mb: None,
            memory_min_mb: None,
            wrapper: vec!["gamemoderun".to_owned(), "mangohud".to_owned()],
            extra_jvm_args: &[],
            extra_game_args: &["--quickPlaySingleplayer".to_owned()],
            env: &[],
            working_dir: Some(custom_dir.clone()),
            log_file: Some(custom_log.clone()),
            resolution: None,
        },
        &json,
        None,
    )
    .expect("build plan");

    assert_eq!(plan.java, PathBuf::from("/opt/jdk/bin/java"));
    assert_eq!(
        plan.wrapper,
        vec!["gamemoderun".to_owned(), "mangohud".to_owned()]
    );
    assert_eq!(plan.working_dir, custom_dir);
    assert_eq!(plan.log_file, custom_log);
    assert_eq!(plan.platform, linux());
    // 自定义 gameDir 会顶掉默认的实例目录。
    expect_pair(
        &plan.args,
        "--gameDir",
        &temp.path().join("custom-game-dir").to_string_lossy(),
    );
    // 额外游戏参数排在最后。
    assert_eq!(
        plan.args.last().map(String::as_str),
        Some("--quickPlaySingleplayer")
    );
    // 不设内存就不该出现 -Xmx。
    assert!(!plan.args.iter().any(|arg| arg.starts_with("-Xmx")));
}

#[test]
fn missing_main_class_is_an_error() {
    let temp = TempDir::new("plan-broken");
    let paths = temp.paths();
    let mut json = fixture("26.3");
    json.main_class.clear();
    let error = build_plan(
        PlanInput {
            paths: &paths,
            platform: linux(),
            java: PathBuf::from("/opt/jdk/bin/java"),
            username: "Steve",
            account: None,
            memory_mb: None,
            memory_min_mb: None,
            wrapper: Vec::new(),
            extra_jvm_args: &[],
            extra_game_args: &[],
            env: &[],
            working_dir: None,
            log_file: None,
            resolution: None,
        },
        &json,
        None,
    );
    assert!(error.is_err(), "empty mainClass must fail");
}

#[test]
fn custom_resolution_feature_is_opt_in() {
    let temp = TempDir::new("plan-resolution");
    let paths = temp.paths();
    let json = fixture("26.3");

    // 没设分辨率：不打开 has_custom_resolution，参数表里就没有 --width/--height。
    let plain = plan_for(&paths, &json, None, None, &[], None);
    assert!(
        position_of(&plain.args, "--width").is_none(),
        "no resolution means no --width"
    );

    // 设了分辨率：特性打开，两个参数都出现。
    let sized = plan_for(&paths, &json, None, None, &[], Some((1920, 1080)));
    expect_pair(&sized.args, "--width", "1920");
    expect_pair(&sized.args, "--height", "1080");
}
