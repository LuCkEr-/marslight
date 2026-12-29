use std::{
    collections::BTreeSet,
    env,
    path::{Path, PathBuf},
};

const STREAM_SLOTS: usize = 4;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let video_player = emit_cfg_aliases();
    if feature("SOFTWARE_VIDEO") {
        check_assembler();
    }
    render_artwork("horizon");
    render_artwork("marslight");
    println!("cargo:rerun-if-env-changed=CMAKE_TOOLCHAIN_FILE");

    #[cfg(windows)]
    configure_windows_resources();

    if env::var_os("CARGO_FEATURE_NATIVE_CORE").is_none() {
        return;
    }
    if video_player && feature("HARDWARE_VIDEO") {
        configure_hardware_video();
    }
    compile_log_shim();

    println!("cargo:rerun-if-changed=vendor/moonlight-common-c/CMakeLists.txt");
    println!("cargo:rerun-if-changed=vendor/moonlight-common-c/marslight-namespace.h");
    println!("cargo:rerun-if-changed=vendor/moonlight-common-c/src");
    println!("cargo:rerun-if-changed=vendor/moonlight-common-c/enet");
    println!("cargo:rerun-if-changed=vendor/moonlight-common-c/nanors");

    let manifest_dir =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest directory"));
    let source_dir = manifest_dir.join("vendor").join("moonlight-common-c");
    // aws-lc-sys versions its Cargo links name. Its generated headers prefix
    // EVP symbols to match the exact archive linked by the Rust dependency.
    let crypto_include = env::vars_os()
        .find_map(|(name, value)| {
            let name = name.to_str()?;
            (name.starts_with("DEP_AWS_LC_") && name.ends_with("_INCLUDE")).then_some(value)
        })
        .expect("aws-lc-sys did not provide its include directory");
    let mut config = cmake::Config::new(source_dir);
    config
        .profile("Release")
        .define("MOONLIGHT_CRYPTO_INCLUDE_DIR", crypto_include)
        .define("MARSLIGHT_STREAM_SLOTS", STREAM_SLOTS.to_string())
        .define("BUILD_SHARED_LIBS", "OFF")
        .define("CMAKE_POSITION_INDEPENDENT_CODE", "ON");
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        // The cmake crate replaces CMAKE_C_FLAGS_RELEASE for Visual Studio
        // to select the Rust-compatible C runtime, dropping its default /O2.
        config.cflag("/O2");
        // CMake then chooses the DLL runtime by itself. Follow Rust instead, so
        // a build with +crt-static does not mix two runtimes.
        let features = env::var("CARGO_CFG_TARGET_FEATURE").unwrap_or_default();
        if features.split(',').any(|feature| feature == "crt-static") {
            config.define("CMAKE_MSVC_RUNTIME_LIBRARY", "MultiThreaded");
        }
    }
    if let Some(toolchain) = env::var_os("CMAKE_TOOLCHAIN_FILE") {
        config.define("CMAKE_TOOLCHAIN_FILE", &toolchain);
    }

    let directory = config.build().join("lib");
    println!("cargo:rustc-link-search=native={}", directory.display());
    link_stream_cores(&directory);

    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rustc-link-lib=ws2_32");
        println!("cargo:rustc-link-lib=winmm");
    } else {
        println!("cargo:rustc-link-lib=pthread");
        println!("cargo:rustc-link-lib=dl");
    }
}

fn feature(name: &str) -> bool {
    env::var_os(format!("CARGO_FEATURE_{name}")).is_some()
}

/// Short names for the feature combinations the sources gate on, so adding a
/// decoder means editing one list here instead of every `#[cfg]`.
///
/// - `video_player`: at least one software decoder is compiled in.
/// - `hardware_decoder`: this build can also decode on the GPU.
/// - `marslight_ffmpeg`: the Linux FFmpeg helper behind `hardware_decoder`.
fn emit_cfg_aliases() -> bool {
    println!("cargo:rustc-check-cfg=cfg(video_player, hardware_decoder, marslight_ffmpeg)");
    let video_player = ["SOFTWARE_VIDEO", "SOFTWARE_HEVC", "SOFTWARE_AV1"]
        .into_iter()
        .any(feature);
    if video_player {
        println!("cargo:rustc-cfg=video_player");
    }
    video_player
}

/// Without an assembler OpenH264 builds plain C++ and does not mention it.
/// Decoding still works, only much slower, so nobody would know why.
fn check_assembler() {
    for name in ["NASM", "OPENH264_NO_ASM", "MARSLIGHT_REQUIRE_SIMD"] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    let assembler = env::var_os("NASM").unwrap_or_else(|| "nasm".into());
    let assembled = env::var("CARGO_CFG_TARGET_ARCH").as_deref() != Ok("x86_64")
        || env::var_os("OPENH264_NO_ASM").is_none()
            && std::process::Command::new(assembler)
                .arg("-v")
                .output()
                .is_ok_and(|output| output.status.success());
    if assembled {
        return;
    }
    // `cargo clean -p` cleans only the debug profile unless it is told otherwise.
    let profile = match env::var("PROFILE").as_deref() {
        Ok("release") => " --release",
        _ => "",
    };
    let message = format!(
        "H.264 will decode without SIMD because NASM was not found or OPENH264_NO_ASM is set. \
        Fix that, then run `cargo clean{profile} -p openh264-sys2 -p marslight`."
    );
    if env::var_os("MARSLIGHT_REQUIRE_SIMD").is_some_and(|value| !value.is_empty()) {
        println!("cargo::error={message}");
        std::process::exit(1);
    }
    println!("cargo:warning={message}");
}

// GNU ar and MSVC lib.exe both use a big-endian first linker member: the
// symbol count, that many object offsets, then NUL-terminated symbol names.
// Inspect the libraries just built, without requiring nm/dumpbin on PATH.
fn archive_symbols(path: &Path) -> BTreeSet<String> {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert!(
        bytes.starts_with(b"!<arch>\n/ ") && bytes.len() >= 72,
        "Missing library index in {}",
        path.display()
    );
    let count = u32::from_be_bytes(bytes[68..72].try_into().unwrap()) as usize;
    let names = &bytes[72 + 4 * count..];
    let decorated = env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86");
    names
        .split(|&byte| byte == 0)
        .take(count)
        .filter_map(|bytes| std::str::from_utf8(bytes).ok())
        .map(|symbol| {
            if decorated {
                let undecorated = symbol.strip_prefix('_').unwrap_or(symbol);
                undecorated.split('@').next().unwrap()
            } else {
                symbol
            }
        })
        // Exclude compiler-generated constants, inline CRT and C11 atomics.
        .filter(|name| {
            name.starts_with(|ch: char| ch.is_ascii_alphabetic())
                && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                && *name != "snprintf"
        })
        .map(str::to_owned)
        .collect()
}

fn link_stream_cores(directory: &Path) {
    let msvc = env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    let archive = |name: &str| {
        archive_symbols(&directory.join(if msvc {
            format!("{name}.lib")
        } else {
            format!("lib{name}.a")
        }))
    };
    // Keep each core before its own ENet archive for one-pass static linkers.
    let libraries = ["moonlight-common-c", "enet"];
    let originals = libraries.map(archive);
    assert!(originals[0].contains("LiStartConnection") && originals[1].contains("enet_time_get"));
    for slot in 0..STREAM_SLOTS {
        let prefix = if slot == 0 {
            String::new()
        } else {
            format!("mars{slot}_")
        };
        for (library, original) in libraries.iter().zip(&originals) {
            let name = format!("{prefix}{library}");
            if slot != 0 {
                let symbols = archive(&name);
                for symbol in original {
                    assert!(
                        !symbols.contains(symbol) && symbols.contains(&format!("{prefix}{symbol}")),
                        "Unisolated {symbol} in {name}. Update vendor/moonlight-common-c/marslight-namespace.h"
                    );
                }
            }
            println!("cargo:rustc-link-lib=static={name}");
        }
    }
}

/// Turns common-c's variadic log callback into finished lines for Rust.
fn compile_log_shim() {
    let source = "native/log_shim.c";
    println!("cargo:rerun-if-changed={source}");
    cc::Build::new().file(source).compile("marslight_log");
}

fn configure_hardware_video() {
    match env::var("CARGO_CFG_TARGET_OS").as_deref() {
        // Media Foundation and Direct3D 11 are part of Windows.
        Ok("windows") => return println!("cargo:rustc-cfg=hardware_decoder"),
        Ok("linux") => {}
        _ => return,
    }
    const PACKAGES: [(&str, &str); 2] = [("libavcodec", "58"), ("libavutil", "56")];
    let source = "native/hardware_video.c";
    println!("cargo:rerun-if-changed={source}");
    let mut helper = cc::Build::new();
    helper.file(source).std("c11");
    // Probe the entire set before emitting link directives. A partial set of
    // development packages must still produce a working software-only build.
    for (name, minimum) in PACKAGES {
        let Ok(library) = pkg_config::Config::new()
            .atleast_version(minimum)
            .cargo_metadata(false)
            .probe(name)
        else {
            println!(
                "cargo:warning=Linux hardware decoding disabled. Install pkg-config and FFmpeg development packages ({name} >= {minimum} unavailable)."
            );
            return;
        };
        helper.includes(library.include_paths);
    }
    helper.compile("marslight_hwvideo");
    // Keep the dependencies after the referencing archive for static linkers.
    for (name, _) in PACKAGES {
        pkg_config::probe_library(name).expect("FFmpeg package disappeared during build");
    }
    println!("cargo:rustc-cfg=marslight_ffmpeg");
    println!("cargo:rustc-cfg=hardware_decoder");
}

#[cfg(windows)]
fn configure_windows_resources() {
    let mut resource = winresource::WindowsResource::new();
    let icon = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("marslight.ico");
    resource.set_icon(icon.to_str().expect("Windows icon path"));
    resource.set("ProductName", "Marslight");
    resource.set("FileDescription", "Marslight GameStream client");
    resource.set("InternalName", "marslight");
    resource.set("OriginalFilename", "marslight.exe");
    resource.set("CompanyName", "Marslight");
    resource.set("ProductVersion", env!("CARGO_PKG_VERSION"));
    resource.set("FileVersion", env!("CARGO_PKG_VERSION"));
    resource
        .compile()
        .expect("could not embed Windows application resources");
}

// GPUI renders full-color SVGs through its image path. Rasterize the static
// illustrations once at build time to keep the launch path small and to use
// exactly the same artwork for the native window and the in-app logo.
fn render_artwork(name: &str) {
    let source = format!("assets/{name}.svg");
    println!("cargo:rerun-if-changed={source}");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let bytes = std::fs::read(source).expect("read artwork");
    let tree = resvg::usvg::Tree::from_data(&bytes, &Default::default()).expect("parse artwork");
    let render = |scale: f32| {
        let size = tree.size().to_int_size().scale_by(scale).unwrap();
        let mut pixels = resvg::tiny_skia::Pixmap::new(size.width(), size.height()).unwrap();
        resvg::render(
            &tree,
            resvg::tiny_skia::Transform::from_scale(scale, scale),
            &mut pixels.as_mut(),
        );
        pixels.encode_png().expect("encode artwork")
    };
    std::fs::write(out.join(format!("{name}.png")), render(1.)).unwrap();
    if name == "marslight" {
        let sizes = [16u32, 24, 32, 48, 64, 128, 256];
        let mut ico = vec![0, 0, 1, 0, sizes.len() as u8, 0];
        let mut images = Vec::new();
        for size in sizes {
            let png = render(size as f32 / tree.size().width());
            let offset = 6 + sizes.len() * 16 + images.len();
            ico.extend([size as u8, size as u8, 0, 0, 1, 0, 32, 0]);
            ico.extend((png.len() as u32).to_le_bytes());
            ico.extend((offset as u32).to_le_bytes());
            images.extend(png);
        }
        ico.extend(images);
        std::fs::write(out.join("marslight.ico"), ico).unwrap();
    }
}
