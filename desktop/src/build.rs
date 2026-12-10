mod resources {
    include!("../build.rs");

    pub(super) fn configure() {
        main();
    }
}

fn main() {
    resources::configure();
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos")
        && std::env::var("PROFILE").as_deref() == Ok("release")
    {
        // Hide Rust v0 symbols while keeping the native Objective-C exports.
        println!("cargo:rustc-link-arg-bin=lupo=-Wl,-unexported_symbol,__R*");
    }
}
