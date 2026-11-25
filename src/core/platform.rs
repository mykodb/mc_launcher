use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Os {
    Windows,
    Linux,
    Osx,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Arch {
    X86,
    X86_64,
    Arm64,
}
impl Os {
    pub fn from_consts(s: &str) -> Option<Self> {
        match s {
            "windows" => Some(Os::Windows),
            "linux" => Some(Os::Linux),
            "macos" | "osx" => Some(Os::Osx),
            _ => None,
        }
    }
    pub fn mc_name(self) -> &'static str {
        match self {
            Os::Windows => "windows",
            Os::Linux => "linux",
            Os::Osx => "osx",
        }
    }
}
impl Arch {
    /// 从 `std::env::consts::ARCH` 风格的字符串构造（macOS ARM 上是 "aarch64"）。
    pub fn from_consts(s: &str) -> Option<Self> {
        match s {
            "x86" | "i686" => Some(Arch::X86),
            "x86_64" => Some(Arch::X86_64),
            "aarch64" | "arm64" => Some(Arch::Arm64),
            _ => None,
        }
    }

    pub fn mc_name(self) -> &'static str {
        match self {
            Arch::X86 => "x86",
            Arch::X86_64 => "x86_64",
            Arch::Arm64 => "arm64",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Platform {
    os: Os,
    arch: Arch,
}

impl Platform {
    pub fn new(os: Os, arch: Arch) -> Self {
        Self { os, arch }
    }

    /// 当前进程所在平台。
    pub fn current() -> Self {
        Self::detect(std::env::consts::OS, std::env::consts::ARCH).unwrap_or_else(|| {
            panic!(
                "unsupported platform: {} {}",
                std::env::consts::OS,
                std::env::consts::ARCH
            )
        })
    }

    /// 用字符串构造，方便单测在 Linux 上模拟 Windows / macOS。
    pub fn detect(os: &str, arch: &str) -> Option<Self> {
        Some(Self::new(Os::from_consts(os)?, Arch::from_consts(arch)?))
    }

    pub fn os(self) -> Os {
        self.os
    }

    pub fn arch(self) -> Arch {
        self.arch
    }

    pub fn os_name(self) -> &'static str {
        self.os.mc_name()
    }

    pub fn arch_name(self) -> &'static str {
        self.arch.mc_name()
    }

    /// classpath 分隔符：Windows `;`，其余 `:`。
    /// （java.library.path 等各类列表分隔符与本值相同，暂时共用一个方法。）
    pub fn classpath_sep(self) -> char {
        match self.os {
            Os::Windows => ';',
            _ => ':',
        }
    }

    /// 可执行文件后缀。
    pub fn exe_suffix(self) -> &'static str {
        match self.os {
            Os::Windows => ".exe",
            _ => "",
        }
    }

    /// java 可执行文件名。
    pub fn java_exe(self) -> &'static str {
        match self.os {
            Os::Windows => "java.exe",
            _ => "java",
        }
    }

    /// 动态库后缀。老 macOS 的 natives 还会出现 `.jnilib`，所以是切片不是单值。
    ///
    /// 注意：这是 Mojang natives 分类器里该平台允许的扩展名，不是“当前系统动态库后缀”，
    /// 判断顺序按数组顺序来（先 .dylib 后 .jnilib）。
    pub fn native_lib_exts(self) -> &'static [&'static str] {
        match self.os {
            Os::Windows => &[".dll"],
            Os::Linux => &[".so"],
            Os::Osx => &[".dylib", ".jnilib"],
        }
    }

    /// natives 分类器里的 OS 段，和 `os_name()` 一致，单独命名避免以后混淆。
    pub fn native_classifier_os(self) -> &'static str {
        self.os_name()
    }

    /// 创建子进程时 Windows 的 `CREATE_NO_WINDOW`（0x08000000），其它平台为 0。
    /// 真正传给 `CommandExt::creation_flags` 的地方在 launch 模块里 `#[cfg(windows)]`。
    pub fn create_no_window_flag(self) -> u32 {
        match self.os {
            Os::Windows => 0x0800_0000,
            _ => 0,
        }
    }

    /// 系统 JDK 的常见安装根目录，按优先级排列。找不到子目录由 java 模块再筛。
    pub fn java_roots(self) -> Vec<PathBuf> {
        match self.os {
            Os::Linux => vec![PathBuf::from("/usr/lib/jvm")],
            Os::Osx => vec![PathBuf::from("/Library/Java/JavaVirtualMachines")],
            Os::Windows => {
                let mut roots = Vec::new();
                if let Ok(program_files) = std::env::var("ProgramFiles") {
                    roots.push(Path::new(&program_files).join("Java"));
                    roots.push(Path::new(&program_files).join("Eclipse Adoptium"));
                }
                if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
                    roots.push(Path::new(&local_app_data).join("Minecraft").join("runtime"));
                }
                roots
            }
        }
    }

    /// 给文件加可执行位（Windows 上为空操作）。
    pub fn make_executable(path: &Path) -> io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(path)?.permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(path, perms)?;
        }
        #[cfg(not(unix))]
        let _ = path;
        Ok(())
    }

    /// 收权限到仅属主可读写（Windows 上为空操作）。
    pub fn restrict_private(path: &Path) -> io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(path)?.permissions();
            perms.set_mode(0o600);
            std::fs::set_permissions(path, perms)?;
        }
        #[cfg(not(unix))]
        let _ = path;
        Ok(())
    }
}

/// 用系统默认浏览器打开 URL。失败就算了——CLI 里已经打印了地址。
pub fn open_url(url: &str) {
    #[cfg(target_os = "linux")]
    let program = "xdg-open";
    #[cfg(target_os = "windows")]
    let program = "explorer";
    #[cfg(target_os = "macos")]
    let program = "open";

    let _ = std::process::Command::new(program)
        .arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_env_consts_names() {
        assert_eq!(Os::from_consts("macos"), Some(Os::Osx));
        assert_eq!(Arch::from_consts("aarch64"), Some(Arch::Arm64));
        let p = Platform::detect("windows", "x86_64").unwrap();
        assert_eq!(p.os_name(), "windows");
        assert_eq!(p.arch_name(), "x86_64");
    }

    #[test]
    fn unknown_platform_is_none() {
        assert!(Platform::detect("freebsd", "x86_64").is_none());
        assert!(Platform::detect("linux", "riscv64").is_none());
    }

    #[test]
    fn separators_and_suffixes_follow_os() {
        let win = Platform::detect("windows", "x86_64").unwrap();
        let lin = Platform::detect("linux", "x86_64").unwrap();
        assert_eq!(win.classpath_sep(), ';');
        assert_eq!(lin.classpath_sep(), ':');
        assert_eq!(win.exe_suffix(), ".exe");
        assert_eq!(lin.exe_suffix(), "");
        assert_eq!(win.java_exe(), "java.exe");
        assert_eq!(win.native_lib_exts(), [".dll"].as_slice());
        assert_eq!(win.create_no_window_flag(), 0x0800_0000);
        assert_eq!(lin.create_no_window_flag(), 0);
    }

    #[test]
    fn macos_keeps_jnilib() {
        let mac = Platform::detect("macos", "aarch64").unwrap();
        assert_eq!(mac.native_classifier_os(), "osx");
        assert_eq!(mac.native_lib_exts(), [".dylib", ".jnilib"].as_slice());
    }

    #[test]
    fn current_platform_is_recognised() {
        let p = Platform::current();
        assert!(["linux", "windows", "osx"].contains(&p.os_name()));
    }

    #[cfg(unix)]
    #[test]
    fn make_executable_sets_mode() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;

        let path = std::env::temp_dir().join(format!("mc_launcher_chmod_{}", std::process::id()));
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(b"#!/bin/sh\n").unwrap();

        Platform::make_executable(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o111, 0o111);

        std::fs::remove_file(&path).unwrap();
    }
}
