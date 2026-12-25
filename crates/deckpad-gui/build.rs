fn main() {
    #[cfg(windows)]
    {
        if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
            let icon_path = "../../packaging/assets/deckpad.ico";
            println!("cargo:rerun-if-changed={icon_path}");
            let mut res = winresource::WindowsResource::new();
            res.set_icon(icon_path);
            res.compile().expect("failed to embed Windows icon resource");
        }
    }
}
