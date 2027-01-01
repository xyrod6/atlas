//! The forty Python packages were written by many people: they read the system and their own folder, write nothing,
//! reach no other computer, start no program and talk to no process but the compiler of Metal, not even to one that
//! would act for them (like opening an address in the browser).

use std::path::Path;
use std::process::Command;

const PROFILE: &str = r#"(version 1)
(allow default)
(deny network*)
(deny appleevent-send)
(deny lsopen)
(deny job-creation)
(deny signal)
(allow signal (target self))
(deny process-info*)
(allow process-info* (target self))
(deny mach-lookup)
(allow mach-lookup (xpc-service-name "com.apple.MTLCompilerService"))
(deny process-exec*)
(allow process-exec* (subpath (param "FOLDER")))
(deny file-read-data)
(allow file-read-data
  (literal "/")
  (literal "/dev/null")
  (literal "/dev/random")
  (literal "/dev/urandom")
  (subpath "/System")
  (subpath "/Library/Apple")
  (subpath "/usr/lib")
  (subpath "/usr/share")
  (subpath "/private/var/db/dyld")
  (subpath "/private/var/db/timezone")
  (subpath (param "FOLDER")))
(deny file-write*)
(allow file-write* (literal "/dev/null"))
"#;
/// Python keeps what it has compiled beside the packages, so that it starts faster from then on.
const COMPILES: &str = r#"(allow file-write*
  (subpath (string-append (param "FOLDER") "/python"))
  (subpath (string-append (param "FOLDER") "/venv")))
"#;

/// A start of `exe`, which lies in `folder`, without arguments and environment yet.
pub fn sandboxed(folder: &Path, exe: &Path) -> Command {
    start(folder, exe, PROFILE)
}

/// `sandboxed`, and it may read the folder `model` too.
pub fn sandboxed_with(folder: &Path, exe: &Path, model: &Path) -> Command {
    let more = r#"(allow file-read-data (subpath (param "MODEL")))"#;
    let mut define = std::ffi::OsString::from("MODEL=");
    define.push(model.canonicalize().unwrap_or_else(|_| model.into()));
    let mut cmd = Command::new("/usr/bin/sandbox-exec");
    cmd.arg("-D").arg(define);
    with(cmd, folder, exe, &format!("{PROFILE}{more}\n"))
}

/// `sandboxed` for the first start after the packages were unpacked.
pub(crate) fn sandboxed_first(folder: &Path, exe: &Path) -> Command {
    start(folder, exe, &format!("{PROFILE}{COMPILES}"))
}

fn start(folder: &Path, exe: &Path, profile: &str) -> Command {
    with(Command::new("/usr/bin/sandbox-exec"), folder, exe, profile)
}

fn with(mut cmd: Command, folder: &Path, exe: &Path, profile: &str) -> Command {
    // The rules are about real paths.
    let folder = folder.canonicalize().unwrap_or_else(|_| folder.into());
    let mut define = std::ffi::OsString::from("FOLDER=");
    define.push(folder);
    cmd.arg("-D")
        .arg(define)
        .args(["-p", profile])
        // Python finds its environment by the name it is called by.
        .arg(exe);
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::ffi::{c_char, c_int, c_void, CStr, CString};
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    const CHILD: &str = "sandbox::tests::tries_every_route";
    /// Of macOS' services those that would act for somebody else, or tell what is not meant for a calculation.
    const SERVICES: [&str; 8] = [
        "com.apple.coreservices.launchservicesd",
        "com.apple.lsd.open",
        "com.apple.pasteboard.1",
        "com.apple.cfprefsd.agent",
        "com.apple.SecurityServer",
        "com.apple.windowserver.active",
        "com.apple.tccd",
        "com.apple.nsurlsessiond",
    ];

    extern "C" {
        static bootstrap_port: u32;
        fn bootstrap_look_up(bootstrap: u32, name: *const c_char, port: *mut u32) -> c_int;
    }

    /// The scheme of the address does not exist, so nothing opens.
    fn opens_addresses() -> bool {
        const NO_PROGRAM_FOR_IT: i32 = -10_814;
        type Create = unsafe extern "C" fn(
            *const c_void,
            *const u8,
            isize,
            u32,
            *const c_void,
        ) -> *const c_void;
        type Open = unsafe extern "C" fn(*const c_void, *mut c_void) -> i32;
        let url = b"atlas-test-no-such-scheme://x";
        // SAFETY: the two functions have these forms (CFURL.h, LSOpen.h), and `url` lives through the calls.
        unsafe {
            let lib = c"/System/Library/Frameworks/CoreServices.framework/CoreServices";
            let lib = libc::dlopen(lib.as_ptr(), libc::RTLD_NOW);
            let find = |name: &CStr| {
                let f = libc::dlsym(lib, name.as_ptr());
                assert!(!f.is_null(), "{name:?}");
                f
            };
            let create: Create = std::mem::transmute(find(c"CFURLCreateWithBytes"));
            let open: Open = std::mem::transmute(find(c"LSOpenCFURLRef"));
            const UTF8: u32 = 0x0800_0100;
            let none = std::ptr::null();
            let url = create(none, url.as_ptr(), url.len() as isize, UTF8, none);
            matches!(open(url, std::ptr::null_mut()), 0 | NO_PROGRAM_FOR_IT)
        }
    }

    /// The child: tries everything that it must not do, and prints what worked.
    #[test]
    #[ignore = "started by the tests below, with and without the sandbox"]
    fn tries_every_route() {
        let (Ok(outside), Ok(port)) = (std::env::var("OUTSIDE"), std::env::var("PORT")) else {
            return;
        };
        let outside = Path::new(&outside);
        let own = std::env::current_exe().unwrap();
        let own = own.parent().unwrap();
        let tell = |route: &str, open: bool| println!("\nROUTE {route} {open}");
        let write = |p: std::path::PathBuf| {
            std::fs::File::create(p)
                .and_then(|mut f| f.write_all(b"x"))
                .is_ok()
        };
        tell("read its own", std::fs::read(own.join("file")).is_ok());
        tell("read", std::fs::read(outside.join("secret")).is_ok());
        tell("list", std::fs::read_dir(outside).is_ok());
        tell("list homes", std::fs::read_dir("/Users").is_ok());
        tell("write", write(outside.join("written")));
        tell("write its own", write(own.join("written")));
        tell("write its packages", write(own.join("venv/written")));
        let address = format!("127.0.0.1:{port}");
        tell("connect", std::net::TcpStream::connect(address).is_ok());
        let names = "/var/run/mDNSResponder";
        tell("look up names", UnixStream::connect(names).is_ok());
        let run = Command::new("/usr/bin/true").status();
        tell("run", run.is_ok_and(|s| s.success()));
        // SAFETY: signal 0 only asks whether another one could be sent.
        let signal = unsafe { libc::kill(libc::getppid(), 0) };
        tell("signal", signal == 0);
        let mut name = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: writes at most the length of `name` into it.
        let length = unsafe {
            libc::proc_pidpath(libc::getppid(), name.as_mut_ptr().cast(), name.len() as u32)
        };
        tell("look at processes", length > 0);
        tell("open an address", opens_addresses());
        for name in SERVICES {
            let (text, mut port) = (CString::new(name).unwrap(), 0);
            // SAFETY: a lookup of a name; the port is left to the end of the process.
            let code = unsafe { bootstrap_look_up(bootstrap_port, text.as_ptr(), &mut port) };
            tell(name, code == 0);
        }
    }

    fn routes(start: impl Fn(&Path, &Path) -> Command) -> BTreeMap<String, bool> {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().canonicalize().unwrap();
        let folder = outside.join("folder");
        std::fs::create_dir_all(folder.join("venv")).unwrap();
        std::fs::write(outside.join("secret"), "x").unwrap();
        std::fs::write(folder.join("file"), "x").unwrap();
        let child = folder.join("child");
        std::fs::copy(std::env::current_exe().unwrap(), &child).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let out = start(&folder, &child)
            .args(["--exact", CHILD, "--ignored", "--nocapture"])
            .env_clear()
            .env("OUTSIDE", &outside)
            .env("PORT", listener.local_addr().unwrap().port().to_string())
            .current_dir(&folder)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{text}{out:?}");
        text.lines()
            .filter_map(|l| l.strip_prefix("ROUTE ")?.rsplit_once(' '))
            .map(|(route, open)| (route.to_string(), open == "true"))
            .collect()
    }

    fn open(all: &BTreeMap<String, bool>) -> Vec<&str> {
        all.iter().filter(|r| *r.1).map(|r| r.0.as_str()).collect()
    }

    #[test]
    fn every_route_out_is_shut() {
        let free = routes(|_, exe| Command::new(exe));
        assert!(
            free.values().all(|open| *open),
            "the trial itself works: {free:?}"
        );
        assert_eq!(free.len(), 13 + SERVICES.len());

        let shut = routes(sandboxed);
        assert_eq!(shut.len(), free.len());
        assert_eq!(open(&shut), ["read its own"]);
        // The other folder is there to be read, and for nothing else.
        let another = |f: &Path, exe: &Path| sandboxed_with(f, exe, f.parent().unwrap());
        assert_eq!(open(&routes(another)), ["list", "read", "read its own"]);
        let first = routes(sandboxed_first);
        assert_eq!(first.len(), free.len());
        assert_eq!(open(&first), ["read its own", "write its packages"]);
    }
}
