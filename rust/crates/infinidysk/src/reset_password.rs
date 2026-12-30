//! Hidden password entry for `infinidysk reset-password`.

use infinidysk_auth::{MAX_PASSWORD_BYTES, reset_password_hash};

/// For the one-shot reset command only. Tokio keeps its signal handlers for the life
/// of the process. Allow cancellation during entry, then let the write report its result.
pub(crate) async fn prompt_password_hash() -> Result<String, &'static str> {
    use std::fs::File;
    use std::io::{ErrorKind, Read as _, Write as _};
    use std::os::unix::fs::OpenOptionsExt as _;
    use std::time::Duration;

    use nix::sys::termios::{LocalFlags, SetArg, Termios, tcgetattr, tcsetattr};
    use nix::unistd::{getpgrp, tcgetpgrp};
    use tokio::signal::unix::{SignalKind, signal};

    const TERMINAL: &str = "use an accessible interactive terminal with normal line editing";
    const HIDE: &str = "cannot turn off terminal echo, password entry stopped";
    const CANCEL: &str = "password entry cancelled";
    const ECHO: LocalFlags = LocalFlags::ECHO.union(LocalFlags::ECHONL);

    struct Restore<'a>(&'a File, Termios);

    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            let _ = tcsetattr(self.0, SetArg::TCSAFLUSH, &self.1);
        }
    }

    async fn read(mut tty: &File, prompt: &[u8]) -> Result<String, &'static str> {
        // tcsetattr can report partial success. Check before inviting input.
        let flags = tcgetattr(tty).map_err(|_| HIDE)?.local_flags;
        if flags.intersects(ECHO) {
            return Err(HIDE);
        }
        if !flags.contains(LocalFlags::ICANON | LocalFlags::ISIG) {
            return Err(TERMINAL);
        }
        tty.write_all(prompt).map_err(|_| TERMINAL)?;
        // Canonical mode returns one line. Leave room for one excess byte and LF.
        let mut bytes = vec![0; MAX_PASSWORD_BYTES + 2];
        let count = loop {
            match tty.read(&mut bytes) {
                Ok(0) => return Err(CANCEL),
                Ok(count) => break count,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return Err(TERMINAL),
            }
        };
        if count > MAX_PASSWORD_BYTES + 1 || bytes[count - 1] != b'\n' {
            return Err("enter a complete line of at most 1024 bytes");
        }
        bytes.truncate(count - 1);
        // A terminal can quote a line break, but a browser password field strips it.
        if bytes.iter().any(|&byte| matches!(byte, 0 | b'\r' | b'\n')) {
            return Err("enter one line without embedded line breaks or NUL bytes");
        }
        String::from_utf8(bytes).map_err(|_| "enter a valid UTF-8 password")
    }

    // A separate descriptor keeps the shell's stdin blocking. Never leave a blocking
    // reader running after cancellation, when the terminal may belong to the shell.
    let tty = File::options()
        .read(true)
        .write(true)
        .custom_flags(nix::libc::O_NONBLOCK)
        .open("/dev/tty")
        .map_err(|_| TERMINAL)?;
    // tcsetattr can suspend a background job with SIGTTOU while it holds the config lock.
    if tcgetpgrp(&tty).map_err(|_| TERMINAL)? != getpgrp() {
        return Err("run reset-password in the foreground");
    }
    let listen = |kind| signal(kind).map_err(|_| "cannot listen for terminal interrupts");
    let mut interrupt = listen(SignalKind::interrupt())?;
    let mut terminate = listen(SignalKind::terminate())?;
    let mut hangup = listen(SignalKind::hangup())?;
    let mut quit = listen(SignalKind::quit())?;
    let mut suspend = listen(SignalKind::from_raw(nix::libc::SIGTSTP))?;
    let original = tcgetattr(&tty).map_err(|_| TERMINAL)?;
    let previous_echo = original.local_flags & ECHO;
    let mut hidden = original.clone();
    hidden.local_flags.remove(ECHO);
    let restore = Restore(&tty, original);
    tcsetattr(&tty, SetArg::TCSAFLUSH, &hidden).map_err(|_| HIDE)?;
    let input = tokio::select! {
        biased;
        _ = interrupt.recv() => Err(CANCEL),
        _ = terminate.recv() => Err(CANCEL),
        _ = hangup.recv() => Err(CANCEL),
        _ = quit.recv() => Err(CANCEL),
        _ = suspend.recv() => Err(CANCEL),
        pair = async {
            let password = read(&tty, b"New admin password: ").await?;
            let confirmation = read(
                &tty,
                b"\nCtrl-C cancels only during entry. After confirmation, wait for the result.\n\
                  Repeat new admin password: ",
            ).await?;
            Ok((password, confirmation))
        } => pair,
    };
    drop(restore);
    let _ = (&tty).write_all(b"\n");
    if tcgetattr(&tty).map_err(|_| TERMINAL)?.local_flags & ECHO != previous_echo {
        return Err("cannot restore terminal echo, run stty sane in this terminal");
    }
    let (password, confirmation) = input?;
    tokio::task::spawn_blocking(move || reset_password_hash(&password, &confirmation))
        .await
        .map_err(|_| "could not complete password hashing")?
}
