fn main() {
    #[cfg(feature = "slint-ui")]
    slint_build::compile("ui/mobile.slint").expect("Failed to compile Molvi Mobile Slint UI");
}
