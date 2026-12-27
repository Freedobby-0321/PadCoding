//! Collects the window's page (desktop/ui) and its icon in web/, which is what gets built into the program.

use std::{fs, path::Path};

fn main() {
    let web = Path::new("web");
    fs::create_dir_all(web).expect("web/ can be made");
    for f in ["index.html", "renderer.js", "style.css"] {
        let from = Path::new("../ui").join(f);
        println!("cargo:rerun-if-changed={}", from.display());
        let text = fs::read_to_string(&from).expect("the page is there");
        // The page's own rules, plus the address Tauri's calls go to.
        let text = text.replace("../assets/", "").replace("default-src 'self';", "default-src 'self'; connect-src ipc: http://ipc.localhost;");
        assert!(f != "index.html" || text.contains("connect-src ipc:"), "the page's Content-Security-Policy changed");
        fs::write(web.join(f), text).expect("web/ can be written");
    }
    println!("cargo:rerun-if-changed=../assets/icon.png");
    fs::copy("../assets/icon.png", web.join("icon.png")).expect("the icon is there");
    tauri_build::build();
}
