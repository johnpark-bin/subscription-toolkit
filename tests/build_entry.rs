//! 루트 빌드 진입점(`build.sh`/`build.ps1`) 계약 테스트.
//!
//! cargo를 호출하지 않는 경로(도움말, 옵션 검증, `--dry-run` 선택 결과, clean, 최신 산출물 재사용)만
//! 검증한다. `STK_BUILD_CARGO`를 없는 경로로 지정해 빌드 도구 없이도 통과해야 함을 확인한다.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const NO_CARGO: &str = "/nonexistent/cargo";

fn host() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(windows) {
        "windows"
    } else {
        "linux"
    }
}

fn script(target_dir: &Path, args: &[&str]) -> Output {
    let root = env!("CARGO_MANIFEST_DIR");
    let mut command = if cfg!(windows) {
        let mut c = Command::new("powershell");
        c.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(Path::new(root).join("build.ps1"));
        c
    } else {
        let mut c = Command::new("bash");
        c.arg(Path::new(root).join("build.sh"));
        c
    };
    command
        .args(args)
        .current_dir(root)
        .env("CARGO_TARGET_DIR", target_dir)
        .env("STK_BUILD_CARGO", NO_CARGO)
        .output()
        .expect("빌드 스크립트 실행")
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).replace("\r\n", "\n")
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn temp() -> tempfile::TempDir {
    tempfile::tempdir().expect("임시 디렉터리")
}

#[test]
fn help_is_printed_without_tools() {
    let t = temp();
    let o = script(t.path(), &["--help"]);
    assert_eq!(o.status.code(), Some(0));
    let out = stdout(&o);
    for word in [
        "build",
        "run",
        "install",
        "clean",
        "test",
        "--mode <dev|release>",
        "종료 코드",
    ] {
        assert!(out.contains(word), "{word} 누락: {out}");
    }

    let o = script(t.path(), &["test", "--help"]);
    assert_eq!(o.status.code(), Some(0));
    let out = stdout(&o);
    for word in [
        "lint",
        "unit",
        "integration",
        "doc",
        "build_entry",
        "--target stk",
    ] {
        assert!(out.contains(word), "{word} 누락: {out}");
    }
}

#[test]
fn invalid_values_and_unsupported_combinations_exit_2() {
    let t = temp();
    let other = if host() == "linux" { "macos" } else { "linux" };
    let cases: &[&[&str]] = &[
        &[],
        &["deploy"],
        &["build", "--mode", "prod"],
        &["build", "--platform", "ios"],
        &["build", "--platform", "android"],
        &["build", "--platform", other],
        &["build", "--target", "api"],
        &["build", "--format", "docker", "--mode", "release"],
        &["build", "--format", "dmg"],
        &["build", "--push"],
        &["install", "--device", "X"],
        &["build", "--scope", "all"],
        &["build", "--unknown"],
        &["clean"],
        &["clean", "--scope", "everything"],
        &["test", "--type", "e2e"],
        &["test", "--type", "unit,,doc"],
        &["test", "--target", "web"],
        &["test", "--platform", "ios"],
    ];
    for args in cases {
        let o = script(t.path(), args);
        assert_eq!(o.status.code(), Some(2), "{args:?}: {}", stderr(&o));
        assert!(stderr(&o).contains("오류") || args.is_empty(), "{args:?}");
    }
}

#[test]
fn test_selection_defaults_to_full_suite_on_all_platforms() {
    let t = temp();
    let o = script(t.path(), &["test", "--dry-run"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let lines: Vec<String> = stdout(&o).lines().map(str::to_owned).collect();
    let mut expected = Vec::new();
    for p in ["macos", "linux", "windows"] {
        for ty in ["lint", "unit", "integration", "doc"] {
            expected.push(if p == host() {
                format!("test target=stk platform={p} type={ty} mode=dev")
            } else {
                format!(
                    "skip target=stk platform={p} type={ty} (호스트 {}에서 실행 불가)",
                    host()
                )
            });
        }
    }
    assert_eq!(lines, expected);
}

#[test]
fn test_filters_combine_and_dedupe_in_canonical_order() {
    let t = temp();
    let h = host();
    let o = script(
        t.path(),
        &[
            "test",
            "--target",
            "stk",
            "--type",
            "doc,unit,unit",
            "--platform",
            h,
            "--mode",
            "release",
            "--dry-run",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(
        stdout(&o),
        format!(
            "test target=stk platform={h} type=unit mode=release\n\
             test target=stk platform={h} type=doc mode=release\n"
        )
    );
}

#[test]
fn test_on_other_platform_is_reported_as_not_run_not_success() {
    let t = temp();
    let other = if host() == "linux" {
        "windows"
    } else {
        "linux"
    };
    let o = script(t.path(), &["test", "--type", "unit", "--platform", other]);
    assert_eq!(o.status.code(), Some(4), "{}", stderr(&o));
    assert!(stderr(&o).contains(&format!("미실행 {other}/unit")));
    assert!(stderr(&o).contains("전체 성공이 아닙니다"));
}

#[test]
fn build_without_toolchain_fails_with_guidance() {
    let t = temp();
    let o = script(t.path(), &["build"]);
    assert_eq!(o.status.code(), Some(3), "{}", stderr(&o));
    let err = stderr(&o);
    assert!(
        err.contains("요구값") && err.contains("감지값") && err.contains("해결"),
        "{err}"
    );
}

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().expect("부모")).expect("디렉터리");
    std::fs::write(path, "x").expect("파일");
}

fn profile_files(target: &Path, profile: &str) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let dir = target.join(profile);
    let exe = if cfg!(windows) { "stk.exe" } else { "stk" };
    let intermediate = vec![
        dir.join("deps/a.rlib"),
        dir.join("incremental/x/y"),
        dir.join(".fingerprint/f"),
        dir.join("libsubscription_toolkit.rlib"),
    ];
    let output = vec![dir.join(exe), dir.join("stk.d")];
    (intermediate, output)
}

#[test]
fn clean_scopes_remove_only_selected_mode_and_repeat_succeeds() {
    let t = temp();
    let (dev_mid, dev_out) = profile_files(t.path(), "debug");
    let (rel_mid, rel_out) = profile_files(t.path(), "release");
    let unrelated = t.path().join("debug/other-tool");
    for p in dev_mid
        .iter()
        .chain(&dev_out)
        .chain(&rel_mid)
        .chain(&rel_out)
        .chain([&unrelated])
    {
        touch(p);
    }

    let o = script(
        t.path(),
        &["clean", "--scope", "intermediate", "--mode", "release"],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(rel_mid.iter().all(|p| !p.exists()));
    assert!(rel_out.iter().all(|p| p.exists()), "output은 보존");
    assert!(
        dev_mid.iter().chain(&dev_out).all(|p| p.exists()),
        "dev는 보존"
    );

    let o = script(
        t.path(),
        &["clean", "--scope", "output", "--mode", "release"],
    );
    assert_eq!(o.status.code(), Some(0));
    assert!(rel_out.iter().all(|p| !p.exists()));

    // 반복 실행: 이미 없으면 성공
    let o = script(t.path(), &["clean", "--scope", "all", "--mode", "release"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(stderr(&o).contains("이미 없음"));

    let o = script(t.path(), &["clean", "--scope", "all"]);
    assert_eq!(o.status.code(), Some(0));
    assert!(dev_mid.iter().chain(&dev_out).all(|p| !p.exists()));
    assert!(unrelated.exists(), "빌드가 만들지 않은 파일은 보존");
    assert!(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("Cargo.lock")
            .exists()
    );
}

#[cfg(unix)]
fn fake_binary(target: &Path, profile: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = target.join(profile).join("stk");
    std::fs::create_dir_all(bin.parent().expect("부모")).expect("디렉터리");
    std::fs::write(&bin, "#!/bin/sh\necho \"fake-stk $*\"\n").expect("가짜 바이너리");
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("권한");
    bin
}

#[cfg(unix)]
#[test]
fn run_and_install_reuse_fresh_artifact_without_toolchain() {
    let t = temp();
    fake_binary(t.path(), "debug");

    let o = script(t.path(), &["run", "--", "auth", "status"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(stdout(&o), "fake-stk auth status\n");
    assert!(stderr(&o).contains("최신 산출물 재사용"));

    let dest = t.path().join("bin");
    let o = script(
        t.path(),
        &["install", "--dir", dest.to_str().expect("경로")],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let installed = std::fs::read_to_string(dest.join("stk")).expect("설치된 파일");
    assert!(installed.contains("fake-stk"));
}

#[cfg(unix)]
#[test]
fn stale_artifact_requires_rebuild_and_toolchain() {
    let t = temp();
    let bin = fake_binary(t.path(), "release");
    let old = std::fs::File::options()
        .write(true)
        .open(&bin)
        .expect("열기");
    old.set_modified(std::time::UNIX_EPOCH).expect("mtime");
    drop(old);

    let o = script(t.path(), &["run", "--mode", "release"]);
    assert_eq!(o.status.code(), Some(3), "{}", stderr(&o));
    assert!(stdout(&o).is_empty(), "오래된 산출물을 실행하면 안 됨");
}
