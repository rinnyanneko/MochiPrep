// A package names the target triple its executable was built for, and only one built for this
// build's own target may run. Cargo gives the triple to build scripts only, so pass it on.
fn main() {
    let target = std::env::var("TARGET").expect("cargo sets TARGET for build scripts");
    println!("cargo:rustc-env=TARGET={target}");
    println!("cargo:rerun-if-changed=build.rs");
}
