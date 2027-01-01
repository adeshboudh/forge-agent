//! Everything that differs between Unix and Windows, in one place.
//!
//! The rest of the code asks for what it needs ("a file only I can read", "kill
//! this command and everything it started", "the shell to run a command in") and
//! never says how. Each function has a Unix body and a Windows body, so a reader
//! can compare them side by side, and the compiler checks both on each platform's
//! build.
//!
//! Where Windows gets less than Unix, the function says so (NAIVE).

use std::ffi::OsString;
use std::fs::{self, Metadata, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The user's home directory. `HOME` is set by Unix shells and Git Bash;
/// PowerShell and cmd only set `USERPROFILE`.
pub fn home_dir() -> Option<PathBuf> {
    let var = |name| std::env::var_os(name).filter(|v| !v.is_empty());
    var("HOME")
        .or_else(|| var("USERPROFILE"))
        .map(PathBuf::from)
}

/// A path as the model sees it: always `/`, on every platform. Tool results go
/// into the model's context and the session log, so one spelling keeps them
/// the same across machines (and across a session resumed on another).
pub fn slashed(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.into_owned()
    }
}

/// `canonicalize` on Windows gives `\\?\C:\...`. Git, scripts and some Windows
/// tools do not accept that, and in it `/` is not a separator. Drop the prefix;
/// the rest is the same path.
///
/// NAIVE: a network path (`\\?\UNC\...`) stays as it is, and a path over 260
/// characters loses what let it be that long.
pub fn plain(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC") => PathBuf::from(rest),
        _ => path.to_path_buf(),
    }
}

// ---- other processes ----

/// A running program, as the operating system knows it. Nothing here is a name
/// the program chose for itself, such as a window title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    /// The executable's file name: `gedit`, `notepad.exe`. A script is shown as
    /// its interpreter.
    pub name: String,
    pub parent: u32,
    /// When it started, in the system's own units. Ids are used again; an id
    /// with its start time is not.
    pub started: u64,
}

/// `None` when there is no such process, when it is another user's, and on
/// macOS (NAIVE: `libproc` would answer there; nothing here has been written
/// for it yet).
pub fn process(pid: u32) -> Option<Process> {
    #[cfg(target_os = "linux")]
    {
        let exe = fs::read_link(format!("/proc/{pid}/exe")).ok()?;
        let name = exe.file_name()?.to_string_lossy();
        // What the link says once an update has replaced the file.
        let name = name.strip_suffix(" (deleted)").unwrap_or(&name).to_owned();
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // `pid (name) state ppid ...`: the name can contain spaces and
        // brackets, so count from the last one. Start time is field 22.
        let (_, rest) = stat.rsplit_once(')')?;
        let mut fields = rest.split_whitespace();
        let parent = fields.nth(1)?.parse().ok()?;
        let started = fields.nth(17)?.parse().ok()?;
        Some(Process {
            name,
            parent,
            started,
        })
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        };
        use windows_sys::Win32::System::Threading::{
            GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        };

        // SAFETY: every pointer is to a local that outlives its call, every
        // length matches its buffer, and both handles are closed.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return None;
            }
            let mut path = [0u16; 1024];
            let mut length = path.len() as u32;
            let named = QueryFullProcessImageNameW(handle, 0, path.as_mut_ptr(), &mut length);
            let mut times: [FILETIME; 4] = std::mem::zeroed();
            let [created, exited, kernel, user] = &mut times;
            let timed = GetProcessTimes(handle, created, exited, kernel, user);
            CloseHandle(handle);
            if named == 0 || timed == 0 {
                return None;
            }
            let path = String::from_utf16_lossy(&path[..length as usize]);
            let name = path.rsplit('\\').next()?.to_owned();
            let started =
                (u64::from(times[0].dwHighDateTime) << 32) | u64::from(times[0].dwLowDateTime);

            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return None;
            }
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
            let mut more = Process32FirstW(snapshot, &mut entry);
            while more != 0 && entry.th32ProcessID != pid {
                more = Process32NextW(snapshot, &mut entry);
            }
            CloseHandle(snapshot);
            (more != 0).then_some(Process {
                name,
                parent: entry.th32ParentProcessID,
                started,
            })
        }
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = pid;
        None
    }
}

// ---- private files ----

/// Create `dir` and its parents so that only this user can enter it.
///
/// NAIVE on Windows: no permissions are set. A new folder under the user's
/// profile already inherits an ACL that excludes other ordinary users, which is
/// where everything forge writes lives. Production would set an explicit
/// owner-only ACL.
pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
    }
    #[cfg(windows)]
    {
        fs::create_dir_all(dir)
    }
}

/// Make files created with `options` readable by this user only.
pub fn private_file(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600)
    }
    #[cfg(windows)]
    {
        // See `create_private_dir`: the profile's ACL is the protection.
        options
    }
}

/// Whether other users could read this file. `Err` carries what to tell the
/// person, including how to fix it.
pub fn check_owner_only(meta: &Metadata, path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(format!(
                "{} is readable by other users (mode {mode:o}). Run: chmod 600 {}",
                path.display(),
                path.display()
            ));
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        // NAIVE: Windows has no mode bits to read; checking an ACL needs the
        // security API. The profile folder's inherited ACL is what protects it.
        let _ = (meta, path);
        Ok(())
    }
}

/// Restrict an existing file to this user. Used for the control socket on Unix.
#[cfg(unix)]
pub fn restrict_file(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

// ---- killing a command and everything it started ----

/// A command's whole tree of processes.
///
/// Killing only the shell would leave its children running, and holding the
/// output pipe open. Unix does this with a process group; Windows has none that
/// works for this, so it uses a job object: every process the command starts
/// joins the job, and killing the job kills them all.
pub struct ProcessTree(Inner);

#[cfg(unix)]
struct Inner(Option<rustix::process::Pid>);

#[cfg(windows)]
struct Inner(Option<windows_sys::Win32::Foundation::HANDLE>);

// A job handle is just a number the kernel owns.
#[cfg(windows)]
unsafe impl Send for Inner {}
#[cfg(windows)]
unsafe impl Sync for Inner {}

impl ProcessTree {
    /// Take over the process `pid`, which must already be running and, on Unix,
    /// must lead its own process group (see `lead_group`).
    pub fn of(pid: Option<u32>) -> Self {
        #[cfg(unix)]
        {
            Self(Inner(
                pid.and_then(|p| i32::try_from(p).ok())
                    .and_then(rustix::process::Pid::from_raw),
            ))
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::System::JobObjects::*;
            use windows_sys::Win32::System::Threading::{
                OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
            };
            let Some(pid) = pid else {
                return Self(Inner(None));
            };
            // SAFETY: plain Win32 calls; every handle opened here is closed
            // here, except the job, which `Drop` closes.
            unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job.is_null() {
                    return Self(Inner(None));
                }
                // Closing the last handle to the job ends everything in it, so
                // a crash of forge cannot leave a command running.
                let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    (&raw const limits).cast(),
                    std::mem::size_of_val(&limits) as u32,
                );
                let process = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
                // NAIVE: the command runs for an instant before it joins the
                // job, and anything it started in that instant is outside it.
                // Production starts it suspended, assigns it, then resumes.
                let joined = !process.is_null() && AssignProcessToJobObject(job, process) != 0;
                if !process.is_null() {
                    CloseHandle(process);
                }
                if !joined {
                    CloseHandle(job);
                    return Self(Inner(None));
                }
                Self(Inner(Some(job)))
            }
        }
    }

    /// Ask all of it to end, so that a server can close its files. `false` when
    /// this system has no way to ask: Windows can only ask a program that has a
    /// console in common with us.
    pub fn ask(&self) -> bool {
        #[cfg(unix)]
        {
            self.0.0.is_some_and(|pid| {
                rustix::process::kill_process_group(pid, rustix::process::Signal::TERM).is_ok()
            })
        }
        #[cfg(windows)]
        {
            false
        }
    }

    /// Kill the command and everything it started. Safe to call twice.
    pub fn kill(&self) {
        #[cfg(unix)]
        if let Some(pid) = self.0.0 {
            // An error means the group is already gone.
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
        #[cfg(windows)]
        if let Some(job) = self.0.0 {
            // SAFETY: `job` is the handle this value owns.
            unsafe {
                windows_sys::Win32::System::JobObjects::TerminateJobObject(job, 1);
            }
        }
    }
}

#[cfg(windows)]
impl Drop for ProcessTree {
    fn drop(&mut self) {
        if let Some(job) = self.0.0.take() {
            // KILL_ON_JOB_CLOSE ends anything still in it.
            // SAFETY: the handle is owned by this value and closed once.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(job) };
        }
    }
}

/// Make a command about to be spawned lead its own process group, so that
/// `ProcessTree::kill` reaches all of it. A no-op on Windows, where the job
/// object does that after the fact.
pub fn lead_group(command: &mut tokio::process::Command) {
    #[cfg(unix)]
    {
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        // Keep the command's Ctrl-C and Ctrl-Break away from forge's own.
        command.creation_flags(0x0000_0200); // CREATE_NEW_PROCESS_GROUP
    }
}

// ---- the shell the model's commands run in ----

/// The program that runs a command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shell {
    Bash(PathBuf),
    PowerShell(PathBuf),
}

impl Shell {
    pub fn program(&self) -> &Path {
        match self {
            Self::Bash(p) | Self::PowerShell(p) => p,
        }
    }

    /// Arguments that make the shell run `command` and exit.
    pub fn args(&self, command: &str) -> Vec<OsString> {
        match self {
            Self::Bash(_) => vec!["-c".into(), command.into()],
            Self::PowerShell(_) => vec![
                "-NoLogo".into(),
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-Command".into(),
                command.into(),
            ],
        }
    }

    /// What to tell the model, so it writes commands this shell understands.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Bash(_) => "bash",
            Self::PowerShell(_) => "PowerShell",
        }
    }
}

/// The shell for this machine, found once.
///
/// Unix: `bash` from the PATH. Windows: Git for Windows' bash if it is
/// installed, so the commands models write most (grep, `&&`, heredocs) work;
/// otherwise PowerShell. The `bash.exe` in `System32` is not used: it is WSL's
/// launcher, and would run the command inside a Linux VM.
pub fn shell() -> &'static Shell {
    static SHELL: OnceLock<Shell> = OnceLock::new();
    SHELL.get_or_init(find_shell)
}

#[cfg(unix)]
fn find_shell() -> Shell {
    Shell::Bash(PathBuf::from("bash"))
}

#[cfg(windows)]
fn find_shell() -> Shell {
    let env = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let mut candidates: Vec<PathBuf> = Vec::new();
    // `git.exe` sits in <Git>\cmd, <Git>\bin or <Git>\mingw64\bin, so look for
    // <Git>\bin\bash.exe in each folder above it.
    if let Some(git) = on_path("git.exe") {
        for root in git.ancestors().skip(2).take(3) {
            candidates.push(root.join("bin").join("bash.exe"));
        }
    }
    for base in [
        env("ProgramFiles"),
        env("ProgramFiles(x86)"),
        env("LOCALAPPDATA").map(|p| p.join("Programs")),
    ]
    .into_iter()
    .flatten()
    {
        candidates.push(base.join("Git").join("bin").join("bash.exe"));
    }
    if let Some(bash) = candidates.into_iter().find(|p| p.is_file()) {
        return Shell::Bash(bash);
    }
    // PowerShell 7 if present, else the one every Windows has.
    Shell::PowerShell(on_path("pwsh.exe").unwrap_or_else(|| PathBuf::from("powershell.exe")))
}

#[cfg(windows)]
fn on_path(program: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|dir| dir.join(program))
        .find(|p| p.is_file())
}

// ---- starting a process that outlives us ----

/// Stop a process started next from inheriting this one's standard handles.
///
/// Windows hands a child every inheritable handle its parent holds, not only
/// the ones named for it. A detached session started by `forge --detach | cat`
/// (or by a test reading our output) would inherit the pipe we print to, so the
/// reader would never see the end of the output until the session finished.
/// Unix closes this by itself: the child gets exactly the descriptors it is
/// given, and the worker redirects its own.
pub fn keep_std_handles_from_children() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
        use windows_sys::Win32::System::Console::{
            GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
        };
        for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            // SAFETY: the standard handles belong to this process; clearing a
            // flag on one changes who can inherit it, not what it refers to.
            // A missing handle or a failure only means nothing to protect.
            unsafe {
                let handle = GetStdHandle(which);
                if !handle.is_null() {
                    SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
                }
            }
        }
    }
}

// ---- terminal echo ----

/// Terminal input echo, off for as long as this lives. Used while a key is typed.
pub struct EchoOff(Saved);

#[cfg(unix)]
struct Saved(Option<rustix::termios::Termios>);

#[cfg(windows)]
struct Saved(Option<u32>);

impl EchoOff {
    /// Not a terminal (a pipe, a test): nothing is echoed, nothing to hide. A
    /// terminal whose echo cannot be turned off is an error: reading a key
    /// anyway would put it on the screen.
    pub fn new() -> Result<Self, String> {
        #[cfg(unix)]
        {
            use rustix::termios::{LocalModes, OptionalActions, isatty, tcgetattr, tcsetattr};
            let stdin = std::io::stdin();
            if !isatty(&stdin) {
                return Ok(Self(Saved(None)));
            }
            let saved =
                tcgetattr(&stdin).map_err(|e| format!("cannot read terminal settings: {e}"))?;
            let mut quiet = saved.clone();
            quiet.local_modes.remove(LocalModes::ECHO);
            tcsetattr(&stdin, OptionalActions::Now, &quiet)
                .map_err(|e| format!("cannot turn terminal echo off: {e}"))?;
            Ok(Self(Saved(Some(saved))))
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Console::{
                ENABLE_ECHO_INPUT, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, SetConsoleMode,
            };
            // SAFETY: the standard handle is owned by the process, not by us.
            unsafe {
                let handle = GetStdHandle(STD_INPUT_HANDLE);
                let mut mode = 0u32;
                // Fails when stdin is not a console: a pipe, a test.
                if GetConsoleMode(handle, &mut mode) == 0 {
                    return Ok(Self(Saved(None)));
                }
                if SetConsoleMode(handle, mode & !ENABLE_ECHO_INPUT) == 0 {
                    return Err("cannot turn terminal echo off".into());
                }
                Ok(Self(Saved(Some(mode))))
            }
        }
    }
}

impl Drop for EchoOff {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(saved) = &self.0.0 {
            let _ = rustix::termios::tcsetattr(
                std::io::stdin(),
                rustix::termios::OptionalActions::Now,
                saved,
            );
        }
        #[cfg(windows)]
        if let Some(mode) = self.0.0 {
            use windows_sys::Win32::System::Console::{
                GetStdHandle, STD_INPUT_HANDLE, SetConsoleMode,
            };
            // SAFETY: as in `new`.
            unsafe { SetConsoleMode(GetStdHandle(STD_INPUT_HANDLE), mode) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_private_file_is_created_and_a_second_create_new_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secret");
        let mut opts = OpenOptions::new();
        private_file(opts.write(true).create_new(true))
            .open(&path)
            .unwrap();
        let mut opts = OpenOptions::new();
        let again = private_file(opts.write(true).create_new(true)).open(&path);
        assert_eq!(again.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
    }

    #[test]
    fn a_nested_private_dir_is_created() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("a").join("b");
        create_private_dir(&nested).unwrap();
        assert!(nested.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn a_loosened_file_is_reported_with_the_fix() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        fs::write(&path, "x").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let meta = fs::metadata(&path).unwrap();
        let error = check_owner_only(&meta, &path).unwrap_err();
        assert!(error.contains("chmod 600"), "{error}");
    }

    #[test]
    fn the_shell_runs_a_command_and_says_which_it_is() {
        let shell = shell();
        let out = std::process::Command::new(shell.program())
            .args(shell.args("echo hello"))
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).contains("hello"));
        assert!(["bash", "PowerShell"].contains(&shell.name()));
    }

    #[test]
    fn killing_the_tree_ends_a_command_and_what_it_started() {
        // A shell that starts a long sleep in the background, then waits on it.
        let shell = shell();
        let command = match shell {
            Shell::Bash(_) => "sleep 60 & sleep 60",
            Shell::PowerShell(_) => {
                "Start-Process -NoNewWindow ping -ArgumentList '-n','60','127.0.0.1'; Start-Sleep 60"
            }
        };
        let mut std_command = std::process::Command::new(shell.program());
        std_command.args(shell.args(command));
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            std_command.process_group(0);
        }
        let mut child = std_command.spawn().unwrap();
        let tree = ProcessTree::of(Some(child.id()));
        std::thread::sleep(std::time::Duration::from_millis(500));
        tree.kill();
        // The shell is gone promptly, not after the 60 seconds.
        let started = std::time::Instant::now();
        let status = child.wait().unwrap();
        assert!(!status.success());
        assert!(started.elapsed().as_secs() < 20, "the kill did not take");
    }
}
