use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=ZOOTROPE_WORKER_DEPENDENCY_NOTICES");
    let notices = match env::var_os("ZOOTROPE_WORKER_DEPENDENCY_NOTICES") {
        Some(path) => {
            println!("cargo:rerun-if-changed={}", PathBuf::from(&path).display());
            fs::read(path).expect("Could not embed the dependency notices")
        }
        None => b"Dependency notices are provided with official releases.\n".to_vec(),
    };
    fs::write(
        PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("worker-notices.txt"),
        notices,
    )
    .expect("Could not write the worker notices");
    println!("cargo:rerun-if-changed=assets/worker.rc");
    println!("cargo:rerun-if-changed=assets/zootrope.ico");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile_for(
            "assets/worker.rc",
            &["zootrope-worker"],
            embed_resource::NONE,
        )
        .manifest_required()
        .expect("Could not embed the Windows worker icon");
    }
}
