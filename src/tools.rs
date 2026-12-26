//! Outside programs Captionarr uses: ffmpeg/ffprobe (and later whisper for Deep sync).
//! Looked for next to the program, in the data folder's `tools`, then on PATH.
use std::path::PathBuf;
use std::process::Command;

use crate::paths;

fn exe(name: &str) -> String {
    if cfg!(windows) { format!("{name}.exe") } else { name.to_string() }
}

pub fn find(name: &str) -> Option<PathBuf> {
    let file = exe(name);
    for dir in [paths::exe_dir(), paths::data_dir().join("tools"), paths::data_dir().join("tools").join("ffmpeg")] {
        let p = dir.join(&file);
        if p.is_file() {
            return Some(p);
        }
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(&file)).find(|p| p.is_file())
}

pub fn ffprobe() -> PathBuf {
    find("ffprobe").unwrap_or_else(|| PathBuf::from(exe("ffprobe")))
}

pub fn ffmpeg() -> PathBuf {
    find("ffmpeg").unwrap_or_else(|| PathBuf::from(exe("ffmpeg")))
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Priority {
    /// below normal: ffmpeg/ffprobe work gives way to anything you're doing
    Low,
    /// idle: only uses CPU time nothing else wants (speech-to-text)
    Idle,
}

/// A Command for a helper program: no console window, below-normal priority.
pub fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    command_with(program, Priority::Low)
}

pub fn command_with(program: impl AsRef<std::ffi::OsStr>, prio: Priority) -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let class = match prio {
            Priority::Low => 0x0000_4000,  // BELOW_NORMAL_PRIORITY_CLASS
            Priority::Idle => 0x0000_0040, // IDLE_PRIORITY_CLASS
        };
        c.creation_flags(0x0800_0000 | class); // CREATE_NO_WINDOW
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let nice = if prio == Priority::Idle { 19 } else { 10 };
        // SAFETY: setpriority is async-signal-safe; it only lowers this child's own priority
        unsafe {
            c.pre_exec(move || {
                extern "C" {
                    fn setpriority(which: i32, who: u32, prio: i32) -> i32;
                }
                setpriority(0, 0, nice);
                Ok(())
            });
        }
    }
    c
}

/// Run Captionarr itself below normal priority, so its own work (reading audio, matching) never competes
/// with video playback or other programs.
pub fn lower_own_priority() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetPriorityClass, BELOW_NORMAL_PRIORITY_CLASS};
        SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);
    }
}

/// Priority class Windows reports for a running child (to confirm in the log), and its CPU time so far.
#[cfg(windows)]
pub fn child_info(child: &std::process::Child) -> (String, f64) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetPriorityClass, GetProcessTimes};
    let h = child.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE;
    let class = unsafe { GetPriorityClass(h) };
    let name = match class {
        0x40 => "idle",
        0x4000 => "below normal",
        0x20 => "normal",
        0x8000 => "above normal",
        0x80 => "high",
        _ => "unknown",
    };
    let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut c, mut e, mut k, mut u) = (z, z, z, z);
    let ok = unsafe { GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) };
    let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 / 1e7;
    (name.to_string(), if ok != 0 { t(k) + t(u) } else { 0.0 })
}

#[cfg(not(windows))]
pub fn child_info(child: &std::process::Child) -> (String, f64) {
    // /proc/<pid>/stat: field 19 = nice, 14/15 = user/system clock ticks
    let stat = std::fs::read_to_string(format!("/proc/{}/stat", child.id())).unwrap_or_default();
    let f: Vec<&str> = stat.rsplit(')').next().unwrap_or("").split_whitespace().collect();
    let ticks = |i: usize| f.get(i).and_then(|x| x.parse::<f64>().ok()).unwrap_or(0.0);
    (format!("nice {}", f.get(16).unwrap_or(&"?")), (ticks(11) + ticks(12)) / 100.0)
}

// ---------------------------------------------------------------------------------------- running programs
// Programs started for the current job, so Cancel can stop them right away.
static TRACKED: parking_lot::Mutex<Vec<u32>> = parking_lot::Mutex::new(Vec::new());
/// Set while the running job is being cancelled: any program it still starts is stopped at once.
pub static STOPPING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn track(pid: u32) {
    TRACKED.lock().push(pid);
    if STOPPING.load(std::sync::atomic::Ordering::SeqCst) {
        kill_tracked();
    }
}

pub fn untrack(pid: u32) {
    TRACKED.lock().retain(|p| *p != pid);
}

/// Stop every program the current job started (and anything they started).
pub fn kill_tracked() {
    std::mem::take(&mut *TRACKED.lock()).into_iter().for_each(kill);
}

fn kill(pid: u32) {
    #[cfg(windows)]
    let _ = command_with("taskkill", Priority::Low).args(["/F", "/T", "/PID", &pid.to_string()]).output();
    #[cfg(not(windows))]
    let _ = Command::new("kill").args(["-9", &pid.to_string()]).output();
}

/// Stops a program that doesn't get anywhere any more (a drive that stopped answering), so it can't hold up everything
/// that waits. Slow is fine: only no progress at all for this long counts.
pub struct Watch(std::sync::Arc<(parking_lot::Mutex<std::time::Instant>, std::sync::atomic::AtomicBool, std::sync::atomic::AtomicBool)>);

pub fn watch(pid: u32, quiet: std::time::Duration) -> Watch {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let w = std::sync::Arc::new((parking_lot::Mutex::new(std::time::Instant::now()), AtomicBool::new(false), AtomicBool::new(false)));
    let me = w.clone();
    std::thread::spawn(move || {
        while !me.1.load(SeqCst) {
            if me.0.lock().elapsed() > quiet {
                me.2.store(true, SeqCst);
                kill(pid);
                return;
            }
            std::thread::sleep((quiet / 10).min(std::time::Duration::from_secs(2)));
        }
    });
    Watch(w)
}

impl Watch {
    /// It got somewhere.
    pub fn moved(&self) {
        *self.0 .0.lock() = std::time::Instant::now();
    }
    pub fn stopped_it(&self) -> bool {
        self.0 .2.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.0 .1.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn a_program_that_hangs_is_stopped_and_a_slow_one_is_not() {
        let t = Instant::now();
        let mut c = Command::new("sleep").arg("30").spawn().unwrap();
        let w = watch(c.id(), Duration::from_millis(400));
        c.wait().unwrap();
        assert!(w.stopped_it() && t.elapsed() < Duration::from_secs(5));
        let mut c = Command::new("sleep").arg("1").spawn().unwrap();
        let w = watch(c.id(), Duration::from_millis(400));
        for _ in 0..12 {
            std::thread::sleep(Duration::from_millis(100));
            w.moved();
        }
        assert!(c.wait().unwrap().success() && !w.stopped_it());
    }
}

/// Like Command::output, but the program can be stopped by Cancel.
pub fn output(cmd: &mut Command) -> std::io::Result<std::process::Output> {
    let child = cmd.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn()?;
    let pid = child.id();
    track(pid);
    let r = child.wait_with_output();
    untrack(pid);
    r
}

/// Like `output`, but it's stopped when it takes longer than this.
pub fn output_within(cmd: &mut Command, limit: std::time::Duration) -> std::io::Result<std::process::Output> {
    let child = cmd.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn()?;
    let pid = child.id();
    track(pid);
    let w = watch(pid, limit);
    let r = child.wait_with_output();
    untrack(pid);
    if w.stopped_it() { Err(std::io::ErrorKind::TimedOut.into()) } else { r }
}

/// Like Command::status, but the program can be stopped by Cancel.
pub fn status(cmd: &mut Command) -> std::io::Result<std::process::ExitStatus> {
    let mut child = cmd.spawn()?;
    let pid = child.id();
    track(pid);
    let r = child.wait();
    untrack(pid);
    r
}
