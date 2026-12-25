fn main() {
    // "fluent" follows the light or dark setting of Windows.
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("ui/main.slint", config).expect("slint compile");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/kinglet.ico").set("FileDescription", "Kinglet").set("ProductName", "Kinglet");
        res.compile().expect("windows resources");
    }
}
