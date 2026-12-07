//! Bridge exe-diff tests: pin the Value128 boundary and compare `un run`
//! against a plain (no-VM) exe byte-for-byte.
//!
//! These need the built `un` CLI. Integration tests get it from cargo as
//! `CARGO_BIN_EXE_un`, so they live here instead of in lib unit tests
//! (`cargo test -p unvm --lib` does not build the binary).

use std::process::Command;

use unvm::jit_cache::{TAG_ERR, TAG_FLOAT, TAG_INT, TAG_NONE};
use unvm::runtime::obj::{self, Obj};
use unvm::unrt;

const FIXTURE: &str = r#"use io

fn main() -> int
    n: int = 9223372036854775807
    xs: list[int] = [n, 7, 42]
    io.write(n)
    io.write(xs)
    io.write(len(xs))
    try
        io.write(xs[99])
    catch e
        io.write("caught")
    io.write(xs[0])
    -> 0

main()
"#;

const THREE_FRAME_FIXTURE: &str = r#"use io

fn inner() -> int
    x = 1 // 0
    -> x

fn outer() -> int
    -> inner()

fn main() -> none
    io.write(outer())

main()
"#;

fn output(cmd: &mut Command) -> (Vec<u8>, Vec<u8>, i32) {
    let out = cmd.output().expect("un executable must be runnable");
    (out.stdout, out.stderr, out.status.code().unwrap_or(-1))
}

/// Transfer an owned `Obj` into one raw handle (the caller now owns it).
fn raw(o: Obj) -> u64 {
    std::rc::Rc::into_raw(o) as u64
}

/// Consume a raw handle, releasing its one owned strong ref on drop.
fn consume(handle: u64) -> Obj {
    let ptr = handle as *const std::cell::RefCell<obj::ObjData>;
    assert!(!ptr.is_null());
    unsafe { std::rc::Rc::from_raw(ptr) }
}

fn root() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

/// Plain (`un build`) exes need the Windows GNU toolchain's mingw linker
/// (`rust/src/main.rs`), so the exe comparison only runs on Windows. The ABI
/// assertions above still run on every platform.
fn exe_comparison_supported() -> bool {
    if cfg!(windows) {
        true
    } else {
        eprintln!(
            "skipping plain-exe comparison: `un build` requires the Windows GNU toolchain"
        );
        false
    }
}

fn un_exe() -> std::path::PathBuf {
    std::env::var_os("UN_BRIDGE_EXE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_BIN_EXE_un")))
}

#[test]
fn unrt_value_word_bridges_and_plain_exe_match_interpreter() {
    // The additive VM-side bridges must speak the D-109 word, not a u64
    // box handle.
    let v = i64::MIN;
    let word = unrt::unrt_int(v);
    assert_eq!(word.tag(), TAG_INT);
    assert_eq!(word.payload(), v);
    let boxed = unrt::unrt_obj_int_v128(word);
    assert_eq!(unrt::unrt_int_from_obj(boxed), v);
    let float_word = unrt::unrt_float(-0.0);
    assert_eq!(float_word.tag(), TAG_FLOAT);
    assert_eq!(float_word.payload(), (-0.0f64).to_bits() as i64);
    assert_eq!(unrt::unrt_bool(7).payload(), 1);
    assert_eq!(unrt::unrt_none().tag(), TAG_NONE);

    // Heap values and errors keep their Rc identity across the word.
    let err_raw = raw(obj::err_with_header("Error", "bridge boom"));
    let err_word = unrt::unrt_value_from_obj(err_raw);
    assert_eq!(err_word.tag(), TAG_ERR);
    assert_eq!(unrt::unrt_obj_is_err(unrt::unrt_obj_from_value(err_word)), 1);

    // exe-diff pattern: one fixture, scalar + list + caught error, through
    // `un run` and a plain (no-VM) exe, compared byte-for-byte.
    if !exe_comparison_supported() {
        return;
    }
    let root = root();
    let exe = un_exe();
    assert!(exe.is_file(), "missing executable: {}", exe.display());
    let tmp = std::env::temp_dir().join(format!(
        "un_vm_bridge_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp).expect("temp dir");
    let source = tmp.join("bridge.un");
    let target = tmp.join("bridge.exe");
    std::fs::write(&source, FIXTURE).expect("fixture");
    let (run_out, run_err, run_code) = output(Command::new(&exe).current_dir(&root).args([
        "run",
        source.to_str().unwrap(),
    ]));
    let (build_out, build_err, build_code) = output(Command::new(&exe).current_dir(&root).args([
        "build",
        source.to_str().unwrap(),
        "-o",
        target.to_str().unwrap(),
    ]));
    assert_eq!(build_code, 0, "plain build failed: {}", String::from_utf8_lossy(&build_out));
    let (built_out, built_err, built_code) = output(Command::new(&target).current_dir(&root));
    let _ = build_err;
    assert_eq!(run_out, built_out, "`un run` stdout differs from plain exe");
    assert_eq!(run_err, built_err, "`un run` stderr differs from plain exe");
    assert_eq!(run_code, built_code, "exit codes differ");
    let _ = std::fs::remove_dir_all(&tmp);
}

/// Review Focus 4: an uncaught error that crosses three generated frames
/// (`main -> outer -> inner`). The rendered traceback (error header, source
/// spans and frame names; emitted on stdout) must be byte-identical between
/// `un run` and a plain no-VM exe. Also pins the u64 error handle as the
/// deliberate closure/adapter conversion boundary (D-108): writing and taking
/// the pending slot round-trips the exact handle, and the slot then reads empty.
#[test]
fn three_frame_error_word_and_output_match_plain_exe() {
    // ABI pin for the legacy u64 surface kept as the conversion boundary.
    let err = obj::err_with_header("Error", "three-frame boom");
    let h = raw(err);
    assert_eq!(unrt::unrt_write_error(h), 0, "write sentinel must be zero");
    let taken = unrt::unrt_take_error();
    assert_eq!(taken, h, "u64 error handle must round-trip the pending slot");
    assert_eq!(unrt::unrt_take_error(), 0, "pending slot must be empty after take");
    drop(consume(taken));

    if !exe_comparison_supported() {
        return;
    }
    let root = root();
    let exe = un_exe();
    assert!(exe.is_file(), "missing executable: {}", exe.display());
    let tmp = std::env::temp_dir().join(format!(
        "un_three_frame_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp).expect("temp dir");
    let source = tmp.join("three_frame.un");
    let target = tmp.join("three_frame.exe");
    std::fs::write(&source, THREE_FRAME_FIXTURE).expect("fixture");
    let (run_out, run_err, run_code) = output(Command::new(&exe).current_dir(&root).args([
        "run",
        source.to_str().unwrap(),
    ]));
    let (build_out, _build_err, build_code) = output(Command::new(&exe).current_dir(&root).args([
        "build",
        source.to_str().unwrap(),
        "-o",
        target.to_str().unwrap(),
    ]));
    assert_eq!(build_code, 0, "plain build failed: {}", String::from_utf8_lossy(&build_out));
    let (built_out, built_err, built_code) = output(Command::new(&target).current_dir(&root));

    // The VM and the no-VM runtime render uncaught-error tracebacks on
    // stdout (stderr stays empty); pin the three frame names there and
    // compare both streams byte-for-byte.
    let stdout = String::from_utf8_lossy(&run_out);
    assert!(stdout.contains("un: error trace"), "missing trace header: {stdout}");
    for frame in ["outer()", "inner()", "main()"] {
        assert!(stdout.contains(frame), "missing frame {frame:?} in: {stdout}");
    }
    assert!(stdout.contains("int division by zero"), "missing error message: {stdout}");
    assert_eq!(run_out, built_out, "`un run` stdout differs from plain exe");
    assert_eq!(run_err, built_err, "`un run` stderr differs from plain exe");
    assert_eq!(run_code, built_code, "exit codes differ");
    let _ = std::fs::remove_dir_all(&tmp);
}
