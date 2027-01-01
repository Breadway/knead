fn main() {
    let ui = std::env::var("DEP_BREAD_UI_UI_PATH").expect("bread-ui path");
    let config = slint_build::CompilerConfiguration::new().with_library_paths(
        [("bread-ui".into(), std::path::PathBuf::from(ui))]
            .into_iter()
            .collect(),
    );
    slint_build::compile_with_config("ui/shell.slint", config).expect("the UI does not compile");
}
