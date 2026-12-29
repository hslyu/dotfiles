//! Show the composer while selecting a login and forward terminal signals.
use crate::{Launcher, args::Mode, configure_balance, set_home};
use anyhow::Result;
use rustix::process::{Pid, Signal, kill_process};
use std::{
    fs,
    os::unix::{
        fs::{PermissionsExt, symlink},
        process::ExitStatusExt,
    },
    path::Path,
    process::Command,
};
use tokio::{
    io::AsyncWriteExt,
    net::UnixListener,
    process,
    signal::unix::{SignalKind, signal},
};

impl Launcher {
    // Paint the real composer while checking usage. Only the launcher can change
    // this private alias, once, before the TUI opens an account-bound session.
    pub(crate) async fn start(&self, mut cmd: Command, mode: &Mode, preview: &Path) -> Result<()> {
        let tmp = tempfile::Builder::new()
            .prefix("start-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&self.cache)?;
        let home = tmp.path().join("home");
        let socket = tmp.path().join("select");
        let listener = UnixListener::bind(&socket)?;
        symlink(std::path::absolute(preview)?, &home)?;
        set_home(&mut cmd, &home);
        configure_balance(&mut cmd, true, false);
        self.set_history_home(&mut cmd)?;
        cmd.env("CODEX_INLINE_SELECT", socket);
        // An SSH disconnect can signal just the wrapper. Keep the home alive
        // until the terminal process exits, then let TempDir remove it.
        let mut hup = signal(SignalKind::hangup())?;
        let mut term = signal(SignalKind::terminate())?;
        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut child = process::Command::from(cmd).kill_on_drop(true).spawn()?;
        let wait = async {
            let sig = tokio::select! {
                status = child.wait() => return status,
                _ = hup.recv() => Signal::HUP,
                _ = term.recv() => Signal::TERM,
                _ = interrupt.recv() => Signal::INT,
            };
            if let Some(pid) = child.id().and_then(|id| Pid::from_raw(id as i32)) {
                let _ = kill_process(pid, sig);
            }
            child.wait().await
        };
        tokio::pin!(wait);
        let select = async {
            let (client, choice) = tokio::join!(listener.accept(), self.best_account(&[]));
            let (mut stream, _) = client?;
            let result = choice.and_then(|(dir, label)| {
                if dir != preview {
                    let next = tmp.path().join("next");
                    symlink(std::path::absolute(&dir)?, &next)?;
                    fs::rename(next, &home)?;
                }
                Ok((label, mode.defaults(&self.dir, &dir)))
            });
            let data = match result {
                Ok(selection) => serde_json::json!({"Ok": selection}),
                Err(error) => serde_json::json!({"Err": error.to_string()}),
            };
            stream.write_all(&serde_json::to_vec(&data)?).await?;
            Ok::<_, anyhow::Error>(())
        };
        let status = tokio::select! {
            status = &mut wait => status?,
            result = select => { result?; wait.await? }
        };
        drop(tmp);
        std::process::exit(status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(1)))
    }
}
