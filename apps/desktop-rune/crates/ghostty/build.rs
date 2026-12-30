//! Builds libghostty-vt from its pinned source, with the Zig it needs. That takes minutes, so the
//! libraries go into `~/.cache/t3-code-rune`, where every checkout on the machine finds them.
//! `T3_BUILD_CACHE` names another folder.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

const ZIG: &str = "0.17.1";
const SOURCES: [&str; 3] = ["build.rs", "zig/build.zig", "zig/build.zig.zon"];

fn main() {
    let target = env::var("TARGET").expect("cargo sets TARGET");
    println!("cargo:rerun-if-env-changed=WINDOWS_SDK");
    println!("cargo:rerun-if-env-changed=T3_BUILD_CACHE");
    let mut sources = Sha256::new();
    for file in SOURCES {
        println!("cargo:rerun-if-changed={file}");
        sources.update(fs::read(file).expect("the crate has its sources"));
    }
    let version = &hex(&sources.finalize())[..12];
    let cache = env::var_os("T3_BUILD_CACHE").map_or_else(
        || env::home_dir().expect("a home folder").join(".cache/t3-code-rune"),
        PathBuf::from,
    );
    let libraries = cache.join(format!("ghostty-vt-{target}-{version}"));
    // Also builds them again after someone empties the cache.
    println!("cargo:rerun-if-changed={}", libraries.display());
    if !libraries.exists() {
        build(&target, &cache, &libraries);
    }

    println!("cargo:rustc-link-search=native={}", libraries.display());
    for library in ["ghostty-vt", "highway", "simdutf"] {
        println!("cargo:rustc-link-lib=static:+verbatim={library}.lib");
    }
    if target.contains("windows") {
        println!("cargo:rustc-link-lib=ntdll");
    }
}

fn build(target: &str, cache: &Path, libraries: &Path) {
    fs::create_dir_all(cache).expect("the cache folder can be made");
    // Its own folder, so two builds at once do not meet. The last step puts the result in place.
    let work = cache.join(format!("build-{}", std::process::id()));
    let _ = fs::remove_dir_all(&work);
    let project = work.join("project");
    fs::create_dir_all(&project).expect("the build folder can be made");
    for file in &SOURCES[1..] {
        let name = Path::new(file).file_name().expect("a file");
        fs::copy(file, project.join(name)).expect("the project can be copied");
    }

    let mut zig = Command::new(fetch_zig(&work));
    zig.current_dir(&project)
        .env("ZIG_GLOBAL_CACHE_DIR", work.join("cache"))
        .args(["build", "-Dcpu=baseline", "--prefix"])
        .arg(work.join("out"))
        .arg(format!("-Dtarget={}", zig_target(target)));
    // Set where Windows is built on another system.
    if let Some(sdk) = env::var_os("WINDOWS_SDK").filter(|_| target.contains("windows")) {
        let sdk = PathBuf::from(sdk);
        let (include, lib) = (sdk.join("include"), sdk.join("lib"));
        let (include, lib) = (include.display(), lib.display());
        let paths = format!(
            "include_dir={include}\nsys_include_dir={include}\ncrt_dir={lib}\nmsvc_lib_dir={lib}\n\
             kernel32_lib_dir={lib}\ncc_dir={lib}\ndarwin_sdk_dir=\n"
        );
        let file = work.join("libc.txt");
        fs::write(&file, paths).expect("the SDK's paths can be written");
        zig.arg("--libc").arg(file);
    }
    run(&mut zig);

    // Another build may have been quicker, which is as good.
    if fs::rename(work.join("out/lib"), libraries).is_err() {
        assert!(libraries.exists(), "{} cannot be written", libraries.display());
    }
    let _ = fs::remove_dir_all(&work);
}

/// Each release of the library needs one series of Zig, which systems rarely package.
fn fetch_zig(work: &Path) -> PathBuf {
    let host = env::var("HOST").expect("cargo sets HOST");
    let (name, sum) = match host.split_once('-').expect("a target triple") {
        ("x86_64", os) if os.contains("linux") => {
            ("x86_64-linux", "3581863e3cbcfd0fce0efc682ce7e9e93da96668a977791d356a26d2a7e9b17a")
        }
        ("aarch64", os) if os.contains("linux") => {
            ("aarch64-linux", "a1546d5646eb184437918d6635ca6b762a0e889eac09cef720ee7a1ed3fe7795")
        }
        ("x86_64", os) if os.contains("darwin") => {
            ("x86_64-macos", "9af07b20319fbd0c92ee46ad23e81d6a782b1aaea2cfb8dcbff35f1d2c7ddbb7")
        }
        ("aarch64", os) if os.contains("darwin") => {
            ("aarch64-macos", "75f1bc7a1e9852f17ec9a0c1895f767c4ec56d46bc8a834920eece1d0359dd8d")
        }
        ("x86_64", os) if os.contains("windows") => {
            ("x86_64-windows", "b03f477a1943673e02aca0f570e8030dffd536ce1f45cbc4d3326ec31159562e")
        }
        _ => panic!("no Zig is listed for {host}"),
    };
    let end = if host.contains("windows") { "zip" } else { "tar.xz" };
    let folder = format!("zig-{name}-{ZIG}");
    let archive = work.join(format!("{folder}.{end}"));
    let url = format!("https://ziglang.org/download/{ZIG}/{folder}.{end}");
    run(Command::new("curl").args(["-fsSL", "--retry", "3", "-o"]).arg(&archive).arg(url));
    let found = hex(&Sha256::digest(fs::read(&archive).expect("the archive was downloaded")));
    assert_eq!(found, sum, "Zig's archive is not the one that was published");
    // The tar of Windows reads zip files. The one of Git Bash, often found first, does not.
    let tar = env::var_os("SystemRoot").filter(|_| host.contains("windows")).map_or_else(
        || PathBuf::from("tar"),
        |windows| PathBuf::from(windows).join("System32").join("tar.exe"),
    );
    run(Command::new(tar).arg("-xf").arg(&archive).arg("-C").arg(work));
    work.join(folder).join(if host.contains("windows") { "zig.exe" } else { "zig" })
}

fn zig_target(target: &str) -> &'static str {
    match target {
        "x86_64-unknown-linux-gnu" => "x86_64-linux-gnu",
        "aarch64-unknown-linux-gnu" => "aarch64-linux-gnu",
        // The oldest macOS in Info.plist.
        "x86_64-apple-darwin" => "x86_64-macos.13.0",
        "aarch64-apple-darwin" => "aarch64-macos.13.0",
        "x86_64-pc-windows-msvc" => "x86_64-windows-msvc",
        _ => panic!("libghostty-vt has not been built for {target} yet"),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn run(command: &mut Command) {
    let status = command.status().unwrap_or_else(|error| panic!("{command:?}: {error}"));
    assert!(status.success(), "{command:?} failed");
}
