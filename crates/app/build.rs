use std::path::Path;
use std::time::SystemTime;

fn main() {
    let target = std::env::var("TARGET").unwrap_or_default();
    if target.contains("windows") {
        embed_resource::compile("assets/strata.rc", embed_resource::NONE).manifest_optional().unwrap();
    }
    // The static Linux helper that is streamed into WSL distros.
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let helper =
        std::env::var("STRATA_WSL_HELPER").unwrap_or_else(|_| manifest.join("../../target/x86_64-unknown-linux-musl/release/strata-wslhelper").to_string_lossy().into_owned());
    println!("cargo:rerun-if-env-changed=STRATA_WSL_HELPER");
    println!("cargo:rerun-if-changed={helper}");
    println!("cargo:rerun-if-changed=assets/strata.rc");
    println!("cargo:rustc-env=STRATA_WSL_HELPER_PATH={helper}");

    // a helper built before its sources changed would ship old behavior
    let sources = [manifest.join("../wslhelper/src"), manifest.join("../core/src")];
    for s in &sources {
        println!("cargo:rerun-if-changed={}", s.display());
    }
    let built = std::fs::metadata(&helper).and_then(|m| m.modified()).ok();
    let newest = sources.iter().filter_map(|s| newest_in(s)).max();
    if let (Some(built), Some(newest)) = (built, newest) {
        if newest > built {
            let msg = "the WSL helper is older than its sources; run `cargo build --release -p strata-wslhelper --target x86_64-unknown-linux-musl` first";
            if std::env::var("PROFILE").as_deref() == Ok("release") {
                panic!("{msg}");
            }
            println!("cargo:warning={msg}");
        }
    }
}

fn newest_in(dir: &Path) -> Option<SystemTime> {
    let mut newest = None;
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        let t = if p.is_dir() { newest_in(&p) } else { e.metadata().and_then(|m| m.modified()).ok() };
        newest = newest.max(t);
    }
    newest
}
