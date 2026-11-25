//! 安装清单的集成测试：用官方 version json fixture 生成下载计划，断言路径/URL。
//!
//! 不联网——只校验"要下哪些文件、下到哪、从哪下"。

mod common;

use std::path::Path;

use common::{TempDir, fixture};
use mc_launcher::core::install::build_items;
use mc_launcher::{Features, Platform};

fn linux() -> Platform {
    Platform::detect("linux", "x86_64").expect("linux platform")
}

/// 所有目标路径都必须落在数据目录里，不能有 `..` 逃逸或绝对路径拼接。
fn assert_inside(paths: &mc_launcher::Paths, dest: &Path) {
    let root = &paths.data_dir;
    assert!(
        dest.starts_with(root),
        "download target escapes the data dir: {}",
        dest.display()
    );
    assert!(
        !dest.components().any(|part| part.as_os_str() == ".."),
        "download target contains a parent segment: {}",
        dest.display()
    );
}

#[test]
fn legacy_plan_downloads_client_and_libraries() {
    let temp = TempDir::new("install-legacy");
    let paths = temp.paths();
    let json = fixture("1.12.2");
    let items = build_items(&paths, &json, &linux(), Features::default());

    assert!(!items.is_empty(), "1.12.2 should need files");
    for item in &items {
        assert_inside(&paths, &item.dest);
        assert!(!item.url.is_empty(), "every item needs a url");
    }

    // 客户端 jar
    let client = items
        .iter()
        .find(|item| item.dest == paths.versions_dir().join("1.12.2").join("1.12.2.jar"))
        .expect("client jar item");
    assert!(
        client.url.starts_with("https://") && client.url.ends_with("client.jar"),
        "client jar url looks wrong: {}",
        client.url
    );
    assert!(client.size > 0, "client jar should carry its size");

    // 库都在 libraries/ 下，并且带 sha1。
    let libraries: Vec<_> = items
        .iter()
        .filter(|item| item.dest.starts_with(paths.libraries_dir()))
        .collect();
    assert!(libraries.len() > 20, "1.12.2 has many libraries");
    assert!(
        libraries.iter().all(|item| !item.sha1.is_empty()),
        "official libraries all carry sha1"
    );

    // 旧格式的 natives 包不进下载清单（它们由 launch 解压）。
    assert!(
        items
            .iter()
            .all(|item| !item.dest.to_string_lossy().contains("natives-")),
        "natives archives should not be part of the version download plan"
    );
}

#[test]
fn modern_plan_includes_platform_specific_natives() {
    let temp = TempDir::new("install-modern");
    let paths = temp.paths();
    let json = fixture("26.3");
    let items = build_items(&paths, &json, &linux(), Features::default());

    assert!(items.len() > 60, "26.3 has lots of libraries");
    for item in &items {
        assert_inside(&paths, &item.dest);
    }

    let names: Vec<String> = items
        .iter()
        .map(|item| item.dest.to_string_lossy().into_owned())
        .collect();
    // 新格式的 natives 是普通库，按 classifier 进 classpath。
    assert!(
        names.iter().any(|name| name.contains("natives-linux")),
        "modern plan should include linux natives"
    );
    assert!(
        !names.iter().any(|name| name.contains("natives-windows")),
        "windows natives must be filtered out"
    );
    assert!(
        !names.iter().any(|name| name.contains("natives-macos")),
        "macos natives must be filtered out"
    );

    let client = items
        .iter()
        .find(|item| item.dest == paths.versions_dir().join("26.3").join("26.3.jar"))
        .expect("client jar item");
    assert!(client.size > 0);
}

#[test]
fn every_library_lands_in_a_maven_shaped_path() {
    let temp = TempDir::new("install-paths");
    let paths = temp.paths();
    let json = fixture("26.3");
    let items = build_items(&paths, &json, &linux(), Features::default());

    let libraries_dir = paths.libraries_dir();
    for item in items
        .iter()
        .filter(|item| item.dest.starts_with(&libraries_dir))
    {
        let relative = item
            .dest
            .strip_prefix(&libraries_dir)
            .expect("under libraries");
        let parts: Vec<_> = relative.components().collect();
        assert!(
            parts.len() >= 4,
            "library path should be group/artifact/version/file, got {}",
            relative.display()
        );
        assert!(
            relative.extension().and_then(|ext| ext.to_str()) == Some("jar"),
            "library should be a jar: {}",
            relative.display()
        );
        // URL 的最后两段要和磁盘路径对得上（maven 组织方式）。
        let file = relative.file_name().unwrap().to_string_lossy();
        assert!(
            item.url.ends_with(file.as_ref()),
            "url {} should end with {}",
            item.url,
            file
        );
    }
}

#[test]
fn client_jar_follows_the_jar_pointer() {
    let temp = TempDir::new("install-jar-pointer");
    let paths = temp.paths();
    let mut json = fixture("26.3");
    // 模拟加载器 json：自己 id 是 fabric-loader-...，jar 指向父版本。
    json.id = "fabric-loader-test".to_owned();
    json.jar = Some("26.3".to_owned());

    let items = build_items(&paths, &json, &linux(), Features::default());
    let dests: Vec<_> = items.iter().map(|item| item.dest.clone()).collect();
    assert!(
        !dests
            .iter()
            .any(|dest| dest.ends_with("fabric-loader-test/fabric-loader-test.jar")),
        "loader json should not look for its own client jar"
    );
    assert!(
        dests
            .iter()
            .any(|dest| dest == &paths.versions_dir().join("26.3").join("26.3.jar")),
        "client jar should resolve through the parent version"
    );
}

#[test]
fn loader_json_without_client_download_is_skipped() {
    let temp = TempDir::new("install-no-client");
    let paths = temp.paths();
    let mut json = fixture("26.3");
    json.id = "fabric-loader-test".to_owned();
    json.jar = Some("26.3".to_owned());
    // 加载器 json 通常没有 downloads.client：客户端 jar 由父版本提供。
    json.downloads.client = None;

    let items = build_items(&paths, &json, &linux(), Features::default());
    assert!(
        !items.iter().any(
            |item| item.dest.extension().and_then(|ext| ext.to_str()) == Some("jar")
                && item.dest.parent() == Some(&paths.versions_dir().join("fabric-loader-test"))
        ),
        "no client jar item expected without downloads.client"
    );
}
