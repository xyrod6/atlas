//! Links the speech runtime (sherpa-onnx with onnxruntime inside) into the program.
//!
//! The libraries are the project's own release, version and SHA-256 pinned below. The archive is checked before it is
//! unpacked; a wrong one ends the build. They are static, so the finished app carries no dylib that would have to be
//! bundled or signed. It is the "no-tts" build: the other one contains espeak-ng, which is under the GPL.
//!
//! Without a network, put the archive somewhere and name that file in ATLAS_SPEECH_ARCHIVE. It is checked all the same.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

use sha2::{Digest, Sha256};

const RELEASE: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download/v1.13.8";
/// The name of the archive without its ending, and its fingerprint.
const STEM: &str = "sherpa-onnx-v1.13.8-osx-arm64-static-no-tts-lib";
const SHA256: &str = "3d7f9b8a496694af13d9802c33b8133231e397bdef302f543d19468765e83136";
/// Each one before those it needs.
const LIBS: [&str; 10] = [
    "sherpa-onnx-c-api",
    "sherpa-onnx-core",
    "kaldi-decoder-core",
    "sherpa-onnx-kaldifst-core",
    "sherpa-onnx-fstfar",
    "sherpa-onnx-fst",
    "kaldi-native-fbank-core",
    "kissfft-float",
    "ssentencepiece_core",
    "onnxruntime",
];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=ATLAS_SPEECH_ARCHIVE");
    let target = |what: &str| env::var(what).expect("cargo sets the target");
    assert!(
        target("CARGO_CFG_TARGET_OS") == "macos" && target("CARGO_CFG_TARGET_ARCH") == "aarch64",
        "Atlas runs on Macs with Apple silicon only"
    );
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let libs = out.join(STEM).join("lib");
    // Written last, so a build that was interrupted starts over.
    let done = out.join(format!("{STEM}.checked"));
    if !done.is_file() {
        let archive = archive(&out);
        check(&archive);
        run(Command::new("/usr/bin/tar")
            .arg("-xjf")
            .arg(&archive)
            .arg("-C")
            .arg(&out));
        // An archive the user named is theirs to keep.
        if archive.starts_with(&out) {
            fs::remove_file(&archive).expect("remove the unpacked archive");
        }
        fs::write(&done, SHA256).expect("write the mark of a checked runtime");
    }

    println!("cargo:rustc-link-search=native={}", libs.display());
    for lib in LIBS {
        // Not copied into this crate's own library: that would be 90 MB a second time.
        println!("cargo:rustc-link-lib=static:-bundle={lib}");
    }
    println!("cargo:rustc-link-lib=dylib=c++");
    println!("cargo:rustc-link-lib=framework=Foundation");
}

fn archive(out: &Path) -> PathBuf {
    if let Some(given) = env::var_os("ATLAS_SPEECH_ARCHIVE") {
        return PathBuf::from(given);
    }
    let file = out.join(format!("{STEM}.tar.bz2"));
    let address = format!("{RELEASE}/{STEM}.tar.bz2");
    let _ = fs::remove_file(&file);
    let status = Command::new("/usr/bin/curl")
        .args(["--fail", "--location", "--silent", "--show-error"])
        .args(["--proto", "=https", "--retry", "3", "--output"])
        .arg(&file)
        .arg(&address)
        .status();
    // With --retry, the curl of macOS reports success also when it never got through: the file tells.
    assert!(
        status.is_ok_and(|s| s.success()) && file.is_file(),
        "The speech runtime could not be downloaded. The first build needs the internet. Or download {address} \
         yourself and build with ATLAS_SPEECH_ARCHIVE=/path/to/that/file"
    );
    file
}

fn check(archive: &Path) {
    let bytes = fs::read(archive)
        .unwrap_or_else(|e| panic!("cannot read the speech runtime {}: {e}", archive.display()));
    let found: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert!(
        found == SHA256,
        "{} is not the speech runtime this version was made with (SHA-256 {found}, expected {SHA256})",
        archive.display()
    );
}

fn run(command: &mut Command) {
    let status = command
        .status()
        .unwrap_or_else(|e| panic!("cannot run {command:?}: {e}"));
    assert!(status.success(), "{command:?} failed ({status})");
}
