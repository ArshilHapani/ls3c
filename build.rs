use std::{path::Path, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=frontend/src");
    println!("cargo:rerun-if-changed=frontend/index.html");
    println!("cargo:rerun-if-changed=frontend/package.json");
    println!("cargo:rerun-if-changed=frontend/vite.config.ts");
    println!("cargo:rerun-if-env-changed=LS3C_SKIP_FRONTEND_BUILD");

    if std::env::var("LS3C_SKIP_FRONTEND_BUILD").as_deref() == Ok("1") {
        return;
    }

    let frontend_dir = Path::new("frontend");
    if !frontend_dir.join("node_modules").exists() {
        return;
    }

    let status = Command::new("bun")
        .args(["run", "build"])
        .current_dir(frontend_dir)
        .status()
        .or_else(|_| {
            Command::new("npm")
                .args(["run", "build"])
                .current_dir(frontend_dir)
                .status()
        });

    if let Ok(exit) = status
        && !exit.success()
    {
        panic!("frontend build failed with status {exit}");
    }
}
