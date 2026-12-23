#[cfg(target_os = "macos")]
fn main() {
    if std::env::args().any(|arg| arg == "--self-test") {
        let ok = pureshot_app_macos::selftest::run();
        std::process::exit(if ok { 0 } else { 1 });
    }
    pureshot_app_macos::run();
}

#[cfg(not(target_os = "macos"))]
fn main() {}
