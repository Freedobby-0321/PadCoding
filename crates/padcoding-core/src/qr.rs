//! QR codes for a terminal and for a web page.

use qrcode::{Color, QrCode};

/// Rows of modules with a light border of `margin`; true is dark. Empty if the text is too long.
fn modules(text: &str, margin: usize) -> Vec<Vec<bool>> {
    let Ok(code) = QrCode::new(text) else { return Vec::new() };
    let (w, colors) = (code.width(), code.to_colors());
    let at = |x: usize, y: usize| -> bool {
        let inside = (margin..margin + w).contains(&x) && (margin..margin + w).contains(&y);
        inside && colors[(y - margin) * w + x - margin] == Color::Dark
    };
    (0..w + 2 * margin).map(|y| (0..w + 2 * margin).map(|x| at(x, y)).collect()).collect()
}

/// Two rows per line, black on white whatever the terminal's own colours are.
pub fn terminal(text: &str) -> String {
    let rows = modules(text, 2);
    rows.chunks(2).map(|two| {
        let line: String = (0..two[0].len()).map(|x| match (two[0][x], two.get(1).is_some_and(|r| r[x])) {
            (true, true) => '█',
            (true, false) => '▀',
            (false, true) => '▄',
            (false, false) => ' ',
        }).collect();
        format!("\x1b[30;107m{line}\x1b[0m\n")
    }).collect()
}

/// An image for <img src>.
pub fn svg_data_uri(text: &str) -> String {
    let rows = modules(text, 1);
    let size = rows.len();
    let mut path = String::new();
    for (y, row) in rows.iter().enumerate() {
        for (x, _) in row.iter().enumerate().filter(|(_, dark)| **dark) {
            path += &format!("M{x} {y}h1v1h-1z");
        }
    }
    format!("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='320' height='320' viewBox='0 0 {size} {size}' shape-rendering='crispEdges'%3E\
        %3Crect width='100%25' height='100%25' fill='%23fff'/%3E%3Cpath fill='%2316161a' d='{path}'/%3E%3C/svg%3E")
}

#[cfg(test)]
mod tests {
    #[test]
    fn shapes() {
        let t = super::terminal("http://192.168.0.10:7681/?token=abc");
        assert_eq!(t.lines().count(), (29 + 4usize).div_ceil(2)); // version 3 and its border
        assert!(super::svg_data_uri("x").contains("viewBox='0 0 23 23'"));
        assert_eq!(super::terminal(&"x".repeat(5000)), "");
    }
}
