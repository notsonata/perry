/// written by the test `write_ico` of `src/icon.rs`
const ICON: &str = "../build-aux/perry.ico";

fn main() {
    println!("cargo::rerun-if-changed={ICON}");
    let target = std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows");
    // the resource compiler is only on Windows; elsewhere it is no more than checked
    if target && cfg!(windows) {
        // the icon and name that Explorer and the task manager show
        winresource::WindowsResource::new()
            .set_icon(ICON)
            .set("ProductName", "Perry")
            .set("FileDescription", "Perry")
            .compile()
            .expect("compile windows resources");
    }
}
