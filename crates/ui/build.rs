fn main() {
    // Debug builds keep element names and labels so tests can find buttons
    // and click them; release builds leave them out.
    let debug = std::env::var("PROFILE").as_deref() == Ok("debug");
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent".into())
        .with_debug_info(debug);
    if let Err(e) = slint_build::compile_with_config("ui/app.slint", config) {
        // Build scripts report failure by panicking; this is not app code.
        panic!("Slint compile failed: {e}");
    }
}
