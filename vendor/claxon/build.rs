// Copies upstream/src into OUT_DIR, applies patches/*.patch with `patch -p1`, and strips
// the inner attributes and `//!` docs from lib.rs (src/lib.rs supplies them, since
// `include!` forbids inner attributes).
use std::{env, fs, path::Path, process::Command};

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let dst = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &dst);
        } else {
            fs::copy(e.path(), dst).unwrap();
        }
    }
}

fn main() {
    println!("cargo:rerun-if-changed=upstream");
    println!("cargo:rerun-if-changed=patches");
    println!("cargo:rerun-if-changed=build.rs");
    let root = env::var("CARGO_MANIFEST_DIR").unwrap();
    let out = Path::new(&env::var("OUT_DIR").unwrap()).join("claxon");
    let _ = fs::remove_dir_all(&out);
    copy_dir(&Path::new(&root).join("upstream/src"), &out.join("src"));

    let mut patches: Vec<_> = fs::read_dir(Path::new(&root).join("patches"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "patch"))
        .collect();
    patches.sort();
    for p in patches {
        let st = Command::new("patch")
            .args(["-p1", "--batch", "--silent", "-i"])
            .arg(&p)
            .current_dir(&out)
            .status()
            .expect("the `patch` program is required to build vendor/claxon");
        assert!(st.success(), "failed to apply {}", p.display());
    }

    let lib = out.join("src/lib.rs");
    let text = fs::read_to_string(&lib).unwrap();
    let kept: String = text
        .lines()
        .filter(|l| !l.starts_with("//!") && !l.starts_with("#!["))
        .map(|l| format!("{l}\n"))
        .collect();
    fs::write(&lib, kept).unwrap();
}
