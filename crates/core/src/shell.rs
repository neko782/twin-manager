//! Runs commands for a viewer that was allowed to. Each one is a new process; only the folder carries over.
use anyhow::{Context, Result};
use std::{path::{Path, PathBuf}, process::Stdio};
use tokio::{io::{AsyncRead, AsyncReadExt}, process::{Child, Command}, sync::mpsc};

/// What a command printed, or its end.
pub enum Piece {
    Text(String),
    /// `code` is missing if it was ended from outside.
    End { code: Option<i32>, dir: PathBuf },
}

/// Ends the command together with everything it started.
#[cfg(unix)]
struct Tree(i32);
#[cfg(unix)]
impl Tree {
    fn new(child: &Child) -> Option<Tree> {
        child.id().map(|i| Tree(i as i32))
    }
}
#[cfg(unix)]
impl Drop for Tree {
    fn drop(&mut self) {
        unsafe { libc::kill(-self.0, libc::SIGKILL) };
    }
}

/// A job object: Windows ends everything in it when its only handle is closed.
#[cfg(windows)]
struct Tree(std::os::windows::io::OwnedHandle);
#[cfg(windows)]
impl Tree {
    fn new(child: &Child) -> Option<Tree> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::System::JobObjects::*;
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return None;
            }
            let tree = Tree(OwnedHandle::from_raw_handle(job));
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(job, JobObjectExtendedLimitInformation, (&raw const limits).cast(), size_of_val(&limits) as u32) != 0
                && AssignProcessToJobObject(tree.0.as_raw_handle(), child.raw_handle()?) != 0;
            ok.then_some(tree)
        }
    }
}

#[cfg(windows)]
const NO_WINDOW: u32 = 0x0800_0000;

/// The command and the file for the folder it ends in travel as variables, so nothing has to be quoted.
#[cfg(windows)]
const SCRIPT: &str = "$ProgressPreference='SilentlyContinue'; [Console]::OutputEncoding=[Text.UTF8Encoding]::new($false); \
    $tm_run=$env:TM_RUN; $tm_dir=$env:TM_DIR; Remove-Item Env:TM_RUN,Env:TM_DIR; $global:LASTEXITCODE=0; $tm_ok=$true; \
    try { Invoke-Expression $tm_run | Out-Default; $tm_ok=$? } catch { [Console]::Error.WriteLine($_); $tm_ok=$false } \
    finally { [IO.File]::WriteAllText($tm_dir,(Get-Location -PSProvider FileSystem).ProviderPath) }; \
    if ($LASTEXITCODE) { exit $LASTEXITCODE } elseif (-not $tm_ok) { exit 1 }";
#[cfg(not(windows))]
const SCRIPT: &str = "tm_run=$TM_RUN; tm_dir=$TM_DIR; unset TM_RUN TM_DIR; trap 'pwd > \"$tm_dir\"' EXIT; eval \"$tm_run\"";

fn command(run: &str, dir: &Path, note: &Path) -> Command {
    #[cfg(windows)]
    let mut c = {
        let mut c = Command::new("powershell.exe");
        c.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", SCRIPT]).creation_flags(NO_WINDOW);
        c
    };
    #[cfg(not(windows))]
    let mut c = {
        let mut c = Command::new(if cfg!(target_os = "android") { "/system/bin/sh" } else { "/bin/sh" });
        c.args(["-c", SCRIPT]).process_group(0);
        c
    };
    c.env("TM_RUN", run).env("TM_DIR", note).current_dir(dir).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    c
}

/// Where commands start: the user's own folder, or the app's.
pub fn home(own: &Path) -> PathBuf {
    if cfg!(target_os = "android") {
        // There is no home, and what the app keeps should not lie in the way.
        let dir = own.join("commands");
        let _ = std::fs::create_dir_all(&dir);
        return dir;
    }
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).filter(|p| p.is_dir()).unwrap_or_else(|| own.into())
}

async fn copy(mut from: impl AsyncRead + Unpin, to: &mpsc::Sender<Piece>) {
    let mut b: Vec<u8> = vec![];
    loop {
        let mut more = [0; 8192];
        let n = from.read(&mut more).await.unwrap_or(0);
        b.extend(&more[..n]);
        // A letter can be cut in two.
        let whole = match std::str::from_utf8(&b) {
            Err(e) if n > 0 && e.error_len().is_none() => e.valid_up_to(),
            _ => b.len(),
        };
        if whole > 0 {
            let t = String::from_utf8_lossy(&b[..whole]).replace("\r\n", "\n");
            b.drain(..whole);
            if to.send(Piece::Text(t)).await.is_err() {
                return;
            }
        }
        if n == 0 {
            return;
        }
    }
}

/// Runs until the command and everything that holds its output is done. Dropping the future ends it.
pub async fn run(cmd: &str, dir: &Path, own: &Path, to: &mpsc::Sender<Piece>) -> Result<()> {
    let note = own.join(format!("folder-{}", std::process::id()));
    let dir = if dir.is_dir() { dir.to_path_buf() } else { home(own) };
    let mut child = command(cmd, &dir, &note).spawn().context("The shell could not be started")?;
    let _tree = Tree::new(&child).context("The command could not be kept under control")?;
    let (out, err) = (child.stdout.take().context("no output")?, child.stderr.take().context("no output")?);
    tokio::join!(copy(out, to), copy(err, to));
    let code = child.wait().await?.code();
    let now = std::fs::read_to_string(&note).ok().map(|s| PathBuf::from(s.trim_end_matches(['\r', '\n']))).filter(|p| p.is_dir()).unwrap_or(dir);
    let _ = std::fs::remove_file(&note);
    let _ = to.send(Piece::End { code, dir: now }).await;
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::Duration;

    async fn all(cmd: &str, dir: &Path) -> (String, Option<i32>, PathBuf) {
        let (tx, mut rx) = mpsc::channel(4);
        let own = std::env::temp_dir();
        let read = async {
            let mut t = String::new();
            loop {
                match rx.recv().await.unwrap() {
                    Piece::Text(s) => t += &s,
                    Piece::End { code, dir } => return (t, code, dir),
                }
            }
        };
        let (r, got) = tokio::join!(run(cmd, dir, &own, &tx), read);
        r.unwrap();
        got
    }

    #[tokio::test]
    async fn commands() {
        let (t, code, dir) = all("echo \"it's\" 'a \"test\"'; echo ü >&2; cd /usr && (exit 3)", Path::new("/")).await;
        assert!(t.contains("it's a \"test\"\n") && t.contains("ü\n"), "{t}");
        assert_eq!((code, dir.as_path()), (Some(3), Path::new("/usr")));
        assert_eq!(all("pwd; echo $TM_RUN", &dir).await.0, "/usr\n\n");
        // Ending it also ends what it started.
        let mark = std::env::temp_dir().join(format!("tm-shell-{}", std::process::id()));
        let _ = std::fs::remove_file(&mark);
        let (tx, _rx) = mpsc::channel(4);
        let cmd = format!("(sleep 0.6; touch '{}') & wait", mark.display());
        assert!(tokio::time::timeout(Duration::from_millis(200), run(&cmd, &dir, &std::env::temp_dir(), &tx)).await.is_err());
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert!(!mark.exists());
    }
}
