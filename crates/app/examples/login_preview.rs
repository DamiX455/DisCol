slint::include_modules!();

fn main() {
    let w = LoginWindow::new().unwrap();
    w.run().unwrap();
}
