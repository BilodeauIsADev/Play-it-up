fn main() {
    let config = slint_build::CompilerConfiguration::new().with_style("fluent-dark".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("Slint build failed");
    // Explorer, Task Manager and pinned shortcuts show the exe's own icon.
    #[cfg(windows)]
    winresource::WindowsResource::new()
        .set_icon("packaging/windows/play-it-up.ico")
        .compile()
        .expect("Windows resource build failed");
}
