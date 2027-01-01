//! Starts a program without the permissions that the user gave to Atlas.

use std::ffi::{CString, OsStr};
use std::io::Error;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::process::Command;

/// `cmd` without the permissions of Atlas. What a program starts acts for macOS in that program's name: a child of Atlas
/// may press keys everywhere and look at the whole screen as soon as Atlas may. No program that Atlas starts for itself needs that
/// (`claude`, `codex`, the small model, uv), so they answer for themselves.
///
/// To be called when the program (a full path), the arguments and the environment are set.
pub fn disclaimed(mut cmd: Command) -> std::io::Result<Command> {
    type Disclaim = unsafe extern "C" fn(*mut libc::posix_spawnattr_t, libc::c_int) -> libc::c_int;

    /// What the child needs between its birth and the start of the program, when it may not ask for memory any more.
    struct Start {
        attr: libc::posix_spawnattr_t,
        program: CString,
        args: Vec<*mut libc::c_char>,
        env: Vec<*mut libc::c_char>,
        _texts: Vec<CString>,
    }
    // SAFETY: nothing changes it after it is made; the pointers are to `_texts`, which it owns.
    unsafe impl Send for Start {}
    unsafe impl Sync for Start {}
    impl Drop for Start {
        fn drop(&mut self) {
            // SAFETY: `attr` was initialised in `disclaimed` and is used by nobody else.
            unsafe { libc::posix_spawnattr_destroy(&mut self.attr) };
        }
    }

    let text = |s: &OsStr| CString::new(s.as_bytes()).map_err(|_| Error::other("a zero byte"));
    let program = text(cmd.get_program())?;
    let mut args = vec![program.clone()];
    for a in cmd.get_args() {
        args.push(text(a)?);
    }
    let mut env = Vec::new();
    for (k, v) in cmd.get_envs() {
        if let Some(v) = v {
            let mut both = k.to_os_string();
            both.push("=");
            both.push(v);
            env.push(text(&both)?);
        }
    }
    let pointers = |texts: &[CString]| -> Vec<*mut libc::c_char> {
        let all = texts.iter().map(|t| t.as_ptr().cast_mut());
        all.chain([std::ptr::null_mut()]).collect()
    };
    // SAFETY: a lookup of a name; the function has had this form since macOS 10.14.
    let disclaim: Disclaim = unsafe {
        let name = c"responsibility_spawnattrs_setdisclaim";
        let f = libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr());
        if f.is_null() {
            return Err(Error::other(
                "this macOS cannot start it without permissions",
            ));
        }
        std::mem::transmute::<*mut libc::c_void, Disclaim>(f)
    };
    // SAFETY: `attr` is initialised first and destroyed by `Start`.
    let attr = unsafe {
        let mut attr: libc::posix_spawnattr_t = std::ptr::null_mut();
        if libc::posix_spawnattr_init(&mut attr) != 0 {
            return Err(Error::last_os_error());
        }
        attr
    };
    let (argv, envp) = (pointers(&args), pointers(&env));
    args.append(&mut env);
    let mut start = Start {
        attr,
        program,
        args: argv,
        env: envp,
        _texts: args,
    };
    // POSIX_SPAWN_SETEXEC: become the program instead of starting it.
    let flags = libc::POSIX_SPAWN_SETEXEC as libc::c_short;
    // SAFETY: `start.attr` is initialised.
    let set = unsafe {
        libc::posix_spawnattr_setflags(&mut start.attr, flags) == 0
            && disclaim(&mut start.attr, 1) == 0
    };
    if !set {
        return Err(Error::other("it could not be started without permissions"));
    }
    let run = move || {
        let s = &start;
        // SAFETY: `posix_spawn` is a plain system call here; everything it reads was made before the fork. It returns
        // only when it fails.
        let code = unsafe {
            libc::posix_spawn(
                std::ptr::null_mut(),
                s.program.as_ptr(),
                std::ptr::null(),
                &s.attr,
                s.args.as_ptr(),
                s.env.as_ptr(),
            )
        };
        Err(Error::from_raw_os_error(code))
    };
    // SAFETY: `run` takes no lock and no memory.
    unsafe { cmd.pre_exec(run) };
    Ok(cmd)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::process::{Child, Stdio};

    extern "C" {
        fn responsibility_get_pid_responsible_for_pid(pid: libc::pid_t) -> libc::pid_t;
    }

    /// Whose permissions count for `child`, which runs: its own?
    pub(crate) fn answers_for_itself(child: &Child) -> bool {
        let pid = child.id() as libc::pid_t;
        // SAFETY: asks about a process that is not waited for yet.
        pid == unsafe { responsibility_get_pid_responsible_for_pid(pid) }
    }

    #[test]
    fn a_program_does_not_get_the_permissions_of_atlas() {
        let on_its_own = |mut cmd: Command| {
            let mut child = cmd.stdin(Stdio::piped()).spawn().unwrap();
            let own = answers_for_itself(&child);
            drop(child.stdin.take());
            child.wait().unwrap();
            own
        };
        let cat = || Command::new("/bin/cat");
        assert!(!on_its_own(cat()), "a plain child has them");
        assert!(on_its_own(disclaimed(cat()).unwrap()));
    }

    #[test]
    fn a_disclaimed_program_runs_like_any_other() {
        let mut cmd = Command::new("/bin/sh");
        let script = "echo \"$0|$A|$CARGO_PKG_NAME\"; pwd; exit 3";
        cmd.env_clear()
            .args(["-c", script, "one two"])
            .env("A", "b c");
        let out = disclaimed(cmd)
            .unwrap()
            .current_dir("/usr")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(3));
        assert_eq!(String::from_utf8_lossy(&out.stdout), "one two|b c|\n/usr\n");
        let none = disclaimed(Command::new("/not/there")).unwrap().spawn();
        assert_eq!(none.unwrap_err().kind(), std::io::ErrorKind::NotFound);
    }
}
