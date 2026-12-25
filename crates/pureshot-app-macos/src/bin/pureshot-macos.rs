#[cfg(target_os = "macos")]
fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|arg| arg == "--self-test") {
        let ok = pureshot_app_macos::selftest::run();
        std::process::exit(if ok { 0 } else { 1 });
    }
    if args.iter().any(|arg| arg == "--self-test-gui") {
        // 输出目录可由 CI 用 PURESHOT_SMOKE_OUT 指定，默认落在仓库 .temp/ 下。
        let out_dir = std::env::var_os("PURESHOT_SMOKE_OUT")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(".temp/gui-smoke"));
        let ok = pureshot_app_macos::selftest::run_gui(&out_dir);
        std::process::exit(if ok { 0 } else { 1 });
    }
    pureshot_app_macos::run();
}

#[cfg(not(target_os = "macos"))]
fn main() {}
