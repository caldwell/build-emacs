// Copyright © 2012-2024 David Caldwell <david@porkrind.org>
//
// This launcher code is from emacsformacosx.com and is not part of Emacs
// proper. It exists so that there can be a single download that contains
// binaries for all supported Mac OS X versions.
//
// Why not just use a fat binary? Because fat binaries can only hold 1 of
// each architecture and Emacs has multiple x86_64 architectures binaries.
//
// Why are there multiple x86_64 binaries? Because the Emacs source used to
// do OS feature detection at compile time instead of at run-time. So if you
// build Emacs on 10.9 then it would contain hard-coded calls to 10.9 APIs
// and would not run on 10.6. If you compiled it on 10.6, then it would also
// run on 10.9, but it wouldn't take advantage of any of the features in
// 10.9. This has since changed, so this launcher could probably be
// eliminated with some work.
//
// Bug reports for this launcher should go here:
//   https://github.com/caldwell/build-emacs
//
// License:
//
//   This program is free software: you can redistribute it and/or modify
//   it under the terms of the GNU General Public License as published by
//   the Free Software Foundation, either version 3 of the License, or
//   (at your option) any later version.
//
//   This program is distributed in the hope that it will be useful,
//   but WITHOUT ANY WARRANTY; without even the implied warranty of
//   MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
//   GNU General Public License for more details.
//
//   You should have received a copy of the GNU General Public License
//   along with this program.  If not, see <http://www.gnu.org/licenses/>.

use std::error::Error;
use std::vec::Vec;
use std::collections::hash_map::HashMap;
use std::process::Command;
use std::path::{Path,PathBuf};
use std::ffi::{OsString,OsStr};
use std::os::unix::process::CommandExt; // for .exec()
use std::str::FromStr;

use version_compare::Cmp;
use glob::glob;
use regex::Regex;

use dialog::show_dialog;

fn main() {
    env::possibly_dump_environment();
    if let Err(e) = launch() {
        show_dialog("Emacs failed to launch!", &e.to_string())
    }
}

fn launch() -> Result<(), Box<dyn Error>> {
    let version_str = macos::sw_vers_product().wrap_err("sw_vers")?;
    let arch = macos::sysctl_arch().wrap_err("sysctl_arch")?;

    // For some reason the "Open using Rosetta" option gets set on arm machines. This causes `uname` to report
    // x86_64 and the x86_64 binary crashes under Rosetta (the compiler outputs x86_64 instructions that
    // Rosetta doesn't handle). This confuses people so lets just undercut the Finder checkbox and run the
    // proper native exe.
    let rosetta = macos::sysctl_rosetta().wrap_err("sysctl_rosetta")?;
    let arch = if arch == "x86_64" && rosetta { "arm64".to_owned() } else { arch };

    // Support direct symlinks to Emacs.app/Contents/MacOS/Emacs
    let mut exe = std::env::current_exe().wrap_err("Couldn't find bundle path")?;
    while exe.as_path().is_symlink() { exe = std::fs::read_link(&exe).wrap_err1("readlink", &exe.to_string_lossy())? }

    let exe_dir = exe.parent().unwrap_or(Path::new("."));
    let candidates = Candidates::new(&exe_dir);
    if let Some(emacs) = candidates.best_emacs(&arch, &version_str) {
        let mut env = if unsafe { libc::getppid() } == 1 { // Our parent process id is 1 when we get launched from Finder (or the Dock, or some other OS way).
            env::get_shell_environment().or_else::<(),_>(|e| { eprintln!("get_shell_environment failed: {}", e); Ok(env::dedup_environment()) }).unwrap()
        } else {
            env::dedup_environment() // Probably launched from Terminal, inherit env vars in this case.
        };

        // Emacs.app sticks Emacs.app/Contents/MacOS/{bin,libexec} on the end of the PATH when it starts, so if we
        // stick our own architecture dependent paths on the end of the PATH then they will override Emacs's paths
        // while not affecting any user paths.
        let base_dir = exe_dir.canonicalize().wrap_err1("canonicalize", &exe_dir.to_string_lossy())?;
        path_append(&mut env, "PATH", &[&base_dir.join(format!("bin-{}", emacs.id)),
                                        &base_dir.join(format!("libexec-{}", emacs.id))]);

        // libgccjit looks in LIBRARY_PATH, so we need to set that if it is available
        path_append(&mut env, "LIBRARY_PATH", &[&base_dir.join(format!("lib-{}/libgccjit/", emacs.id)),
                                                &base_dir.join(format!("lib-{}/libgccjit/apple-darwin", emacs.id)),
                                                &base_dir.join(format!("lib-{}/libgccjit/sdk-libs", emacs.id))]);

        // Launch! Looks like it always errors because when exec() is successful it never returns
        Err(Command::new(emacs.exe.clone())
            .args(std::env::args_os().skip(1))
            .env_clear()
            .envs(env)
            .exec()).wrap_err1("exec", &emacs.exe.to_string_lossy())?
    }

    show_dialog("This application will not run on your computer. Sorry!",
                &format!("The Emacs Launcher detected OS version {} on {} architecture.\n\nThe detected Emacs binaries are:\n{}",
                         version_str, arch,
                         match candidates.0.iter().map(|v| format!("• arch {}, min OS {}\n", v.arch, v.version)).collect::<Vec<String>>().join("") {
                             s if s == "" => String::from("None. :-("),
                             s => s,
                         }
                ));
   Ok(())
}

#[derive(Clone,Debug)]
struct Variant {
    exe: PathBuf,
    arch: String,
    version: String,
    id: String,
}

struct Candidates(Vec<Variant>);

impl Candidates {
    pub fn new(dir: &Path) -> Self {
        let file_re = Regex::new(r"^.*-(.+)-([\d._]+)$").unwrap();
        let candidates_glob = format!("{}/Emacs-*", glob::Pattern::escape(&dir.to_string_lossy()));
        Candidates(glob(&candidates_glob).wrap_err1("glob", &candidates_glob).unwrap()
            .filter_map(|p| p.ok())
            .filter_map(|file| {
                file_re.captures(&file.to_string_lossy())
                    .map(|c| { Variant{
                                   exe: file.clone(),
                                   arch: c[1].to_owned(),
                                   version: c[2].replace("_",".").to_owned(),  // see the 'combine-and-package' script in the build-emacs repo
                                   id: format!("{}-{}", &c[1], &c[2]),
                    }})
            })
            .collect())
    }

    pub fn best_emacs<'a>(&'a self, arch: &str, os_version: &str) -> Option<&'a Variant> {
        // This errs on the side of inclusiveness if the os_version cannot be parsed as a version for some reason.
        let mut compat: Vec<&Variant> = self.0.iter().filter(|v| v.arch == arch && version_compare::compare(&v.version, os_version) != Ok(Cmp::Gt)).collect();
        compat.sort_by(|a,b| version_compare::compare(&b.version, &a.version).unwrap_or(Cmp::Eq).ord().unwrap());
        compat.first().map(|v|*v)
    }
}

// Append directories to a path env var (but only if the directories exist)
fn path_append(env: &mut HashMap<OsString,OsString>, var: &str, additions: &[&Path]) {
    let var = OsString::from_str(var).unwrap();
    let mut new = env.get(&var).cloned().unwrap_or_default();
    for dir in additions.iter().filter(|dir| dir.is_dir()) {
        if !new.is_empty() { new.push(OsStr::new(":")) }
        new.push(dir.as_os_str());
    }
    if !new.is_empty() {
        env.insert(var, new);
    }
}

trait WrapError<T> {
    fn wrap_err(self, message: &str) -> Result<T, Box<dyn Error>>;
    fn wrap_err1(self, message: &str, arg: &str) -> Result<T, Box<dyn Error>>;
}

impl<T,E: std::fmt::Display> WrapError<T> for Result<T,E> {
    fn wrap_err(self, message: &str) -> Result<T, Box<dyn Error>> {
        self.map_err(|e| format!("{message}: {e}").into())
    }
    fn wrap_err1(self, message: &str, arg: &str) -> Result<T, Box<dyn Error>> {
        self.map_err(|e| format!("{message}({arg}): {e}").into())
    }
}

mod env {
    use std::error::Error;
    use std::vec::Vec;
    use std::collections::hash_map::HashMap;
    use std::process::Command;
    use std::ffi::OsString;

    const DUMP_ENV_NAME: &str = "EMACS_LAUNCHER_PLEASE_DUMP_YOUR_ENV";
    use std::os::unix::io::FromRawFd;

    use crate::maybe_utf8::MaybeUTF8;

    pub fn possibly_dump_environment() {
        if let Some(fd_s) = std::env::var_os(DUMP_ENV_NAME) {
            let fd = fd_s.to_string_lossy().parse::<i32>().unwrap_or(1);
            let writer = unsafe { std::fs::File::from_raw_fd(fd) };
            let mut env = vec![];
            for (k, v) in std::env::vars_os() {
                if k != DUMP_ENV_NAME {
                    env.push([MaybeUTF8::new(k),MaybeUTF8::new(v)]);
                }
            }
            if let Err(e) = serde_json::to_writer(writer, &env) {
                eprintln!("couldn't serialize: {}\n", e);
                std::process::exit(1);
            }

            std::process::exit(0);
        }
    }

    fn pipe() -> Result<(std::fs::File, std::fs::File), std::io::Error> {
        let mut fds: [libc::c_int; 2] = [0,0];
        let res = unsafe { libc::pipe(fds.as_mut_ptr()) };
        if res != 0 {
            return Err(std::io::Error::last_os_error());
        }
        unsafe { Ok((std::fs::File::from_raw_fd(fds[0]),
                     std::fs::File::from_raw_fd(fds[1]))) }
    }

    pub fn get_shell_environment() -> Result<HashMap<OsString,OsString>, Box<dyn Error>> {
        use std::os::unix::io::AsRawFd;
        use std::io::Read;

        fn osstr(s: &str) -> OsString { OsString::from(s) }
        let (mut reader, writer) = pipe()?;
        let mut command = Command::new(std::env::var_os("SHELL").unwrap_or(osstr("sh")));
        let mut child = command.args([osstr("--login"), osstr("-c"), std::env::current_exe()?.into_os_string()])
                                        .env(DUMP_ENV_NAME, format!("{}", writer.as_raw_fd()))
                                        .stdin(std::process::Stdio::null())
                                        .spawn()?;
        drop(writer); // force parent to close writer
        let mut env_raw = Vec::new();
        let r2end = reader.read_to_end(&mut env_raw);
        let status = child.wait()?; // Make sure we call wait
        if !status.success() { Err(format!("Command: {command:?}\nFailed: {status}"))? }
        let _count = r2end?;

        // This dedupes environment variables as a side effect (see comment in dedup_environment())
        let mut env: HashMap<OsString,OsString> = HashMap::new();
        for e in serde_json::from_slice::<Vec<[MaybeUTF8;2]>>(&env_raw)? {
            env.insert(e[0].clone().into(), e[1].clone().into());
        }

        Ok(env)
    }

    pub fn dedup_environment() -> HashMap<OsString,OsString> {
        // This dedupes environment variables. Mac OS X 10.10
        // (Yosemite) always gives us 2 PATHs(!!)  See:
        // https://github.com/caldwell/build-emacs/issues/39 This iterates
        // through such that the last key wins, which is what we want since the
        // first PATH is always the boring PATH=/usr/bin:/bin:/usr/sbin:/sbin
        let mut env: HashMap<OsString,OsString> = HashMap::new();
        for (k, v) in std::env::vars_os() {
            env.insert(k,v);
        }
        env
    }
}

mod dialog { // Cocoa native dialog for fatal errors
    use objc2_foundation::{ns_string, NSAutoreleasePool, NSString};
    use objc2_app_kit::*;
    use objc2::MainThreadMarker;

    pub fn show_dialog(message: &str, info: &str) {
        let mtm = MainThreadMarker::new().unwrap();
        let _pool = unsafe { NSAutoreleasePool::new() };
        let app = NSApp(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str(message));
        alert.setInformativeText(&NSString::from_str(info));
        alert.addButtonWithTitle(ns_string!("Quit"));
        alert.runModal();
    }
}

mod maybe_utf8 { // Is all this worth a more readable serialization between the parent and child??
    use std::ffi::{OsString};

    #[derive(serde::Serialize, serde::Deserialize, Clone)]
    #[serde(untagged)]
    pub enum MaybeUTF8 {
        UTF8(String),
        Raw(OsString),
    }

    impl MaybeUTF8 {
        pub fn new(s: OsString) -> MaybeUTF8 {
            match s.to_str() {
                Some(s) => MaybeUTF8::UTF8(String::from(s)),
                None    => MaybeUTF8::Raw(s),
            }
        }
    }

    impl From<MaybeUTF8> for OsString {
        fn from(s: MaybeUTF8) -> Self {
            match s {
                MaybeUTF8::Raw(s)  => s,
                MaybeUTF8::UTF8(s) => OsString::from(s),
            }
        }
    }
}

mod macos {
    use std::error::Error;
    use std::ffi::{c_char,c_int,c_void};
    use std::io::ErrorKind;
    use libc::size_t;
    use crate::WrapError;

    /// Unsafe because T *must* be a zeroable type (so no references or NonZero<>).
    unsafe fn sysctl<T>(name: &std::ffi::CStr) -> Result<T, std::io::Error> {
        // Not in libc :-(
        unsafe extern "C" { fn sysctlbyname(name: *const c_char, oldp: *mut c_void, oldlenp: *mut size_t, newp: *mut c_void, newlen: size_t) -> c_int; }

        let mut value: T = unsafe { std::mem::zeroed() };
        let mut len: size_t = std::mem::size_of_val(&value);
        if unsafe { sysctlbyname(name.as_ptr(),
                                 &mut value as *mut _ as *mut c_void,
                                 &mut len as *mut size_t,
                                 std::ptr::null::<c_void>() as *mut c_void, 0) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(value)
    }

    // sysctl -in sysctl.proc_translated
    pub fn sysctl_rosetta() -> Result<bool, std::io::Error> {
        let translated: u32 = match unsafe { sysctl(c"sysctl.proc_translated") } { // Safe because u32 is zeroable.
            // If sysctl.proc_translated doesn't exist then it's gotta be either a very old or a future system, in which case it's not running under rosetta.
            Err(errno) if errno.kind() == ErrorKind::NotFound => { return Ok(false) }
            Err(errno) => { return Err(errno) }
            Ok(v) => v,
        };
        Ok(translated != 0)
    }

    // sysctl -n hw.machine / uname -m
    pub fn sysctl_arch() -> Result<String, std::io::Error> {
        let arch_bytes: [u8; 64] = unsafe { sysctl(c"hw.machine")? }; // Safe because [u8;64] is zeroable.
        Ok(std::ffi::CStr::from_bytes_until_nul(&arch_bytes).wrap_err("from_cstr").expect("no null in arch string").to_string_lossy().into_owned())
    }

    // sw_vers -productVersion
    pub fn sw_vers_product() -> Result<String, Box<dyn Error>> {
        use objc2_foundation::{ns_string,NSDictionary,NSString,NSURL};
        unsafe {
            let version = NSDictionary::<NSString,NSString>::dictionaryWithContentsOfURL_error(&NSURL::fileURLWithPath(ns_string!("/System/Library/CoreServices/SystemVersion.plist")))
                .wrap_err("Reading /System/Library/CoreServices/SystemVersion.plist")?;
            let Some(v) = version.valueForKey(ns_string!("ProductVersion")) else {
                Err("No ProductVersion in /System/Library/CoreServices/SystemVersion.plist".to_string())?
            };
            Ok(v.to_string())
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use super::maybe_utf8::MaybeUTF8;

    fn capture(command: &str) -> Result<String, Box<dyn Error>> {
        Ok(String::from_utf8(Command::new("sh").arg("-c").arg(command).output()?.stdout)?)
    }

    fn build_candidates(dir: &Path) -> Candidates {
        std::fs::create_dir_all(dir).expect("create_dir_all");
        for arch in ["arm64", "x86_64"] {
            for os in ["10_10", "10_15", "11", "12", "15", "26"] {
                std::fs::write(dir.join(&format!("Emacs-{arch}-{os}")),
                               &format!("#!/bin/sh\necho 'Hello from {arch} {os}'\n")).expect("fs::write");
            }
        }
        let candidates = Candidates::new(dir);
        assert_eq!(candidates.0.len(), 2 * 6);
        candidates
    }

    #[test]
    fn test_candidates() {
        let tmp_dir = tempfile::TempDir::new().expect("TmpDir");

        let candidates = build_candidates(tmp_dir.path());

        assert_eq!(candidates.best_emacs("arm64",  "27").unwrap().exe,    tmp_dir.path().join("Emacs-arm64-26"));
        assert_eq!(candidates.best_emacs("arm64",  "26").unwrap().exe,    tmp_dir.path().join("Emacs-arm64-26"));
        assert_eq!(candidates.best_emacs("arm64",  "25").unwrap().exe,    tmp_dir.path().join("Emacs-arm64-15"));
        assert_eq!(candidates.best_emacs("arm64",  "15").unwrap().exe,    tmp_dir.path().join("Emacs-arm64-15"));
        assert_eq!(candidates.best_emacs("arm64",  "14").unwrap().exe,    tmp_dir.path().join("Emacs-arm64-12"));
        assert_eq!(candidates.best_emacs("arm64",  "13").unwrap().exe,    tmp_dir.path().join("Emacs-arm64-12"));
        assert_eq!(candidates.best_emacs("arm64",  "12").unwrap().exe,    tmp_dir.path().join("Emacs-arm64-12"));
        assert_eq!(candidates.best_emacs("x86_64", "26").unwrap().exe,    tmp_dir.path().join("Emacs-x86_64-26"));
        assert_eq!(candidates.best_emacs("x86_64", "11").unwrap().exe,    tmp_dir.path().join("Emacs-x86_64-11"));
        assert_eq!(candidates.best_emacs("x86_64", "10.16").unwrap().exe, tmp_dir.path().join("Emacs-x86_64-10_15"));
        assert_eq!(candidates.best_emacs("x86_64", "10.15").unwrap().exe, tmp_dir.path().join("Emacs-x86_64-10_15"));
        assert_eq!(candidates.best_emacs("x86_64", "10.14").unwrap().exe, tmp_dir.path().join("Emacs-x86_64-10_10"));
        assert_eq!(candidates.best_emacs("x86_64", "10.13").unwrap().exe, tmp_dir.path().join("Emacs-x86_64-10_10"));
        assert_eq!(candidates.best_emacs("x86_64", "10.12").unwrap().exe, tmp_dir.path().join("Emacs-x86_64-10_10"));
        assert_eq!(candidates.best_emacs("x86_64", "10.11").unwrap().exe, tmp_dir.path().join("Emacs-x86_64-10_10"));
        assert_eq!(candidates.best_emacs("x86_64", "10.10").unwrap().exe, tmp_dir.path().join("Emacs-x86_64-10_10"));
        assert_eq!(candidates.best_emacs("x86_64", "10.9").map(|v| &v.exe), None, "os version too low gets nothing");
        assert_eq!(candidates.best_emacs("x86_64", "x").unwrap().exe,    tmp_dir.path().join("Emacs-x86_64-26"), "bad os version number gets highest");
    }

    #[test]
    fn test_weird_dir_names() {
        let tmp_dir = tempfile::TempDir::new().expect("TmpDir");

        build_candidates(&tmp_dir.path().join("[haha"));
        build_candidates(&tmp_dir.path().join("**"));
        build_candidates(&tmp_dir.path().join("x**x"));
        build_candidates(&tmp_dir.path().join("x*x"));
        build_candidates(&tmp_dir.path().join("]"));
        build_candidates(&tmp_dir.path().join("*"));
    }

    #[test]
    fn test_path_append() {
        let mut env = HashMap::from([(OsString::from("var_a"), OsString::from("a:b")),
                                     (OsString::from("var_b"), OsString::from("c")),
                                     (OsString::from("var_d"), OsString::from("c:d")),
        ]);
        path_append(&mut env, "var_a", &[Path::new("/tmp/"),Path::new("/usr/")]);
        assert_eq!(env[&OsString::from("var_a")], OsString::from("a:b:/tmp/:/usr/"));

        path_append(&mut env, "var_b", &[]);
        assert_eq!(env[&OsString::from("var_b")], OsString::from("c"));

        path_append(&mut env, "var_c", &[Path::new("/tmp/"),Path::new("/usr/")]);
        assert_eq!(env[&OsString::from("var_c")], OsString::from("/tmp/:/usr/"));

        path_append(&mut env, "var_d", &[Path::new("/something/that/really/shouldn't/exist/")]);
        assert_eq!(env[&OsString::from("var_d")], OsString::from("c:d"));

        path_append(&mut env, "var_e", &[Path::new("/something/that/really/shouldn't/exist/")]);
        assert_eq!(env.get(&OsString::from("var_e")), None);
    }

    #[test]
    fn test_maybe_utf8() {
        assert!(matches!(MaybeUTF8::new("hello".into()), MaybeUTF8::UTF8(_)));

        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            assert!(matches!(MaybeUTF8::new(OsString::from_vec(vec![0x41, 0x42, 0x81, 0x82, 0xff])), MaybeUTF8::Raw(_)));

            let a = vec![MaybeUTF8::new("hi".into()),
                         MaybeUTF8::new("there".into()),
                         MaybeUTF8::new(OsString::from_vec(vec![255, 254, 253]))];
            assert_eq!(serde_json::to_string(&a).expect("serde_json::to_string"), "[\"hi\",\"there\",{\"Unix\":[255,254,253]}]");
        }

        let b: Vec<MaybeUTF8> = serde_json::from_slice("[\"hi\",\"there\",{\"Unix\":[255,254,253]}]".as_bytes()).expect("serde_json::from_slice");
        assert!(matches!(b[0], MaybeUTF8::UTF8(_)));
        assert!(matches!(b[1], MaybeUTF8::UTF8(_)));
        assert!(matches!(b[2], MaybeUTF8::Raw(_)));
    }

    #[test]
    fn sysctl_arch_works() {
        let arch = macos::sysctl_arch().expect("sysctl_arch()");
        let os_arch = capture("uname -m").expect("uname command").trim().to_owned();
        assert_eq!(arch, os_arch);
    }

    #[test]
    /// Note: to properly test this you should also run (on an aarch mac): cargo test --target x86_64-apple-darwin
    fn sysctl_works() {
        let translated = macos::sysctl_rosetta().expect("sysctl_rosetta()");
        let rosetta = capture("sysctl -in sysctl.proc_translated").expect("sysctl command").trim() == "1";
        assert_eq!(translated, rosetta);
    }

    #[test]
    fn sw_vers_works() {
        let product_version = macos::sw_vers_product().expect("sw_vers_product()");
        let os_product_version = capture("sw_vers -productVersion").expect("sw_vers command").trim().to_owned();
        assert_eq!(product_version, os_product_version);
    }
}
