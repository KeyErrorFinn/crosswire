fn main() {
    // The UI is embedded into the binary at compile time; rebuild when it changes.
    println!("cargo:rerun-if-changed=../ui");
    tauri_build::build()
}
