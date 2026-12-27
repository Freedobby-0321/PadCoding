//! Collects the window's page (desktop/ui) and its icon in web/, which is what gets built into the program.

use std::{fs, path::Path};

fn main() {
    let web = Path::new("web");
    fs::create_dir_all(web).expect("web/ can be made");
    for f in ["index.html", "renderer.js", "style.css"] {
        let from = Path::new("../ui").join(f);
        println!("cargo:rerun-if-changed={}", from.display());
        let text = fs::read_to_string(&from).expect("the page is there");
        fs::write(web.join(f), text.replace("../assets/", "")).expect("web/ can be written");
    }
    println!("cargo:rerun-if-changed=../assets/icon.png");
    fs::copy("../assets/icon.png", web.join("icon.png")).expect("the icon is there");
    tauri_build::build();
}
