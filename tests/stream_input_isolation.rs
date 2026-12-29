//! A new connection can be a background tile from its very first packet.
#![cfg(feature = "native-core")]

use std::path::Path;

// Inspect the actual object containing LiStartConnection in each Cargo-built
// archive. GNU ar and MSVC lib.exe both index members by big-endian offsets.
// The separate InputStream object must still export all pointer APIs.
fn connection_object(archive: &[u8]) -> &[u8] {
    assert!(archive.starts_with(b"!<arch>\n/ "));
    let read_u32 = |at: usize| u32::from_be_bytes(archive[at..at + 4].try_into().unwrap()) as usize;
    let count = read_u32(68);
    let index = archive[72 + 4 * count..]
        .split(|&byte| byte == 0)
        .take(count)
        .position(|symbol| symbol.ends_with(b"LiStartConnection"))
        .expect("missing native connection entry point");
    let offset = read_u32(72 + 4 * index);
    let size: usize = std::str::from_utf8(&archive[offset + 48..offset + 58])
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    &archive[offset + 60..offset + 60 + size]
}

#[test]
fn connecting_never_synthesizes_mouse_input_in_any_slot() {
    for prefix in ["", "mars1_", "mars2_", "mars3_"] {
        let name = if cfg!(target_env = "msvc") {
            format!("{prefix}moonlight-common-c.lib")
        } else {
            format!("lib{prefix}moonlight-common-c.a")
        };
        let archive = std::fs::read(Path::new(env!("OUT_DIR")).join("lib").join(&name)).unwrap();
        let object = connection_object(&archive);
        let mouse_api = b"LiSendMouse";
        assert!(
            !object
                .windows(mouse_api.len())
                .any(|bytes| bytes == mouse_api),
            "{name} bypasses the focused stream's mouse routing during connection"
        );
    }
}
