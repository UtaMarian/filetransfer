fn main() {
    println!("cargo::rerun-if-changed=../../installer/app.ico");
    let mut res = winresource::WindowsResource::new();
    res.set_icon("../../installer/app.ico").set("FileDescription", "FileTransfer").set("ProductName", "FileTransfer");
    res.compile().expect("embedding the icon failed");
}
