fn main() {
    if std::env::var("TARGET").as_deref() == Ok("wasm32-unknown-unknown") {
        // Stream decoding has a depth limit; the browser binary does not need rust-lld's
        // 1 MiB default stack. The allocator can still grow for full-size protocol frames.
        println!("cargo:rustc-link-arg-bin=app=-zstack-size=524288");
    }
}
