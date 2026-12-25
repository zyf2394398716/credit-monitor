#[path = "src/icon.rs"]
mod icon;

fn main() {
    println!("cargo:rerun-if-changed=src/icon.rs");
    println!("cargo:rerun-if-changed=build.rs");
    let sizes = [16usize, 24, 32, 48, 256];
    let mut head = vec![0, 0, 1, 0, sizes.len() as u8, 0];
    let mut body = Vec::new();
    for size in sizes {
        let pixels = icon::pixels(size, 60.0, [95.0, 211.0, 176.0]);
        let mask = size.div_ceil(32) * 4 * size;
        let length = (40 + pixels.len() + mask) as u32;
        head.extend([size as u8, size as u8, 0, 0, 1, 0, 32, 0]);
        head.extend(length.to_le_bytes());
        head.extend(((6 + 16 * sizes.len() + body.len()) as u32).to_le_bytes());
        for field in [40u32, size as u32, size as u32 * 2, 1 | 32 << 16, 0, 0, 0, 0, 0, 0] {
            body.extend(field.to_le_bytes());
        }
        for row in pixels.chunks(size * 4).rev() {
            body.extend(row);
        }
        body.extend(std::iter::repeat_n(0u8, mask));
    }
    head.extend(body);
    let path = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("app.ico");
    std::fs::write(&path, head).unwrap();
    winresource::WindowsResource::new()
        .set_icon(path.to_str().unwrap())
        .set("ProductName", "额度")
        .set("FileDescription", "AI 额度看板")
        .compile()
        .unwrap();
}
