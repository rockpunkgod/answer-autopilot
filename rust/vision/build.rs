fn main() {
    if std::env::var_os("CARGO_FEATURE_OCR").is_none() {
        return;
    }
    let build = std::path::PathBuf::from(
        std::env::var_os("OPENCV_BUILD")
            .expect("OPENCV_BUILD must point to the OpenCV 4.13 Windows SDK build directory"),
    );
    println!("cargo:rerun-if-env-changed=OPENCV_BUILD");
    println!("cargo:rerun-if-changed=native/ops.cpp");
    println!("cargo:rerun-if-changed=native/chat_ops.cpp");
    println!("cargo:rerun-if-changed=native/choice_ops.cpp");
    println!("cargo:rerun-if-changed=native/question_oval.cpp");
    cc::Build::new()
        .cpp(true)
        .flag_if_supported("/EHsc")
        .include(build.join("include"))
        .file("native/ops.cpp")
        .file("native/chat_ops.cpp")
        .file("native/choice_ops.cpp")
        .file("native/question_oval.cpp")
        .compile("vision_image_ops");
    let sort = std::env::var_os("XSS_INCLUDE")
        .expect("XSS_INCLUDE must point to x86-simd-sort 5adb334 src/");
    let font = std::env::var_os("FREETYPE_SOURCE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::Path::new(&sort)
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("freetype-VER-2-14-3")
        });
    println!("cargo:rerun-if-env-changed=FREETYPE_SOURCE");
    println!("cargo:rerun-if-changed=native/font.c");
    let mut ft = cc::Build::new();
    ft.warnings(false)
        .include(font.join("include"))
        .define("FT2_BUILD_LIBRARY", None)
        .file("native/font.c");
    for unit in [
        "autofit/autofit",
        "base/ftbase",
        "base/ftbbox",
        "base/ftbdf",
        "base/ftbitmap",
        "base/ftcid",
        "base/ftdebug",
        "base/ftfstype",
        "base/ftgasp",
        "base/ftglyph",
        "base/ftgxval",
        "base/ftinit",
        "base/ftmm",
        "base/ftotval",
        "base/ftpatent",
        "base/ftpfr",
        "base/ftstroke",
        "base/ftsynth",
        "base/ftsystem",
        "base/fttype1",
        "base/ftwinfnt",
        "bdf/bdf",
        "bzip2/ftbzip2",
        "cff/cff",
        "cid/type1cid",
        "gzip/ftgzip",
        "lzw/ftlzw",
        "pcf/pcf",
        "pfr/pfr",
        "psaux/psaux",
        "pshinter/pshinter",
        "psnames/psnames",
        "raster/raster",
        "sdf/sdf",
        "sfnt/sfnt",
        "smooth/smooth",
        "svg/svg",
        "truetype/truetype",
        "type1/type1",
        "type42/type42",
        "winfonts/winfnt",
    ] {
        ft.file(font.join("src").join(unit).with_extension("c"));
    }
    ft.compile("vision_freetype");
    let zlib = std::env::var_os("ZLIB_NG_BUILD")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::Path::new(&sort)
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("zlib-ng-build")
        });
    println!("cargo:rerun-if-env-changed=ZLIB_NG_BUILD");
    println!("cargo:rerun-if-changed=native/deflate.c");
    cc::Build::new()
        .include(&zlib)
        .file("native/deflate.c")
        .compile("vision_deflate");
    println!("cargo:rustc-link-search=native={}", zlib.display());
    println!("cargo:rustc-link-lib=static=zlibstatic");
    println!("cargo:rerun-if-env-changed=XSS_INCLUDE");
    println!("cargo:rerun-if-changed=native/order.cpp");
    cc::Build::new()
        .cpp(true)
        .std("c++17")
        .flag_if_supported("/EHsc")
        .flag("/arch:AVX2")
        .include(sort)
        .file("native/order.cpp")
        .compile("vision_batch_order");
    println!(
        "cargo:rustc-link-search=native={}",
        build.join("x64/vc16/lib").display()
    );
    println!("cargo:rustc-link-lib=opencv_world4130");
}
