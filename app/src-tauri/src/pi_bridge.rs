use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all(serialize = "camelCase", deserialize = "snake_case"))]
pub struct PiSession {
    socket_path: String,
    cwd: String,
    pid: u32,
    created_at: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PiModel {
    pub provider: String,
    pub id: String,
    pub thinking: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnsurePiSessionRequest {
    pub folder: String,
    #[serde(default)]
    pub reuse_only: bool,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub thinking: Option<String>,
}

fn parse_pi_models(output: &str) -> Vec<PiModel> {
    let mut rows = output
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>());
    rows.find(|cols| cols.starts_with(&["provider", "model"]));
    rows.filter(|cols| cols.len() >= 6)
        .map(|cols| PiModel {
            provider: cols[0].into(),
            id: cols[1].into(),
            thinking: cols[4] == "yes",
        })
        .collect()
}

impl EnsurePiSessionRequest {
    fn validate(&self) -> Result<(), String> {
        let folder = self.folder.trim();
        if self.folder.contains(['\0', '\n', '\r'])
            || !(folder == "~" || folder.starts_with("~/") || folder.starts_with('/'))
        {
            return Err("Pi folder must be an absolute path, ~ or ~/path on the host".into());
        }
        for (name, value) in [("provider", &self.provider), ("model", &self.model)] {
            if let Some(value) = value {
                if value.is_empty()
                    || value.starts_with('-')
                    || value.chars().any(|c| c.is_whitespace() || c.is_control())
                {
                    return Err(format!("Invalid Pi {name}"));
                }
            }
        }
        if self.provider.is_some() && self.model.is_none() {
            return Err("Pi provider requires a model".into());
        }
        if !matches!(
            self.thinking.as_deref(),
            None | Some("off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max")
        ) {
            return Err("Invalid Pi thinking level".into());
        }
        Ok(())
    }
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

// Both local and SSH commands run through POSIX sh, independent of the login shell.
const HOST_PATH: &str = r#"set -eu
old_path=${PATH:-}
PATH=
IFS=:
set -f
for dir in "$HOME/.local/bin" "$HOME/.pi/agent/bin" /opt/homebrew/bin /usr/local/bin $old_path; do
  case ":$PATH:" in *":$dir:"*) continue ;; esac
  [ -z "$dir" ] || PATH="${PATH:+$PATH:}$dir"
done
set +f
unset IFS
export PATH
"#;

// Match scripts/pi-reader without taking a conversation lock during discovery.
const MODELS: &str = r#"PI_OFFLINE=1 pi --no-extensions --extension "$HOME/Tools/pi-nvim/extension.ts" --no-approve --list-models"#;

// tmux 3.2a treats even a quoted argv ending in ';' as a command separator.
// Escape it at the tmux boundary, after the shell has assembled the argument list.
fn launch_script(canon: &str, request: &EnsurePiSessionRequest, launcher: &[&str]) -> String {
    let mut args = launcher[1..].to_vec();
    // Unattended detached tmux launches cannot answer interactive project-trust prompts.
    args.push("--no-approve");
    for (flag, value) in [
        ("--provider", &request.provider),
        ("--model", &request.model),
        ("--thinking", &request.thinking),
    ] {
        if let Some(value) = value {
            args.extend([flag, value]);
        }
    }
    let args = args
        .into_iter()
        .map(shell_quote)
        .collect::<Vec<_>>()
        .join(" ");
    let launcher = shell_quote(launcher[0]);
    let canon = shell_quote(canon);
    format!(
        r#"command -v tmux >/dev/null || {{ echo 'Cannot find tmux on PATH' >&2; exit 1; }}
pi_reader=$(command -v {launcher}) || {{ echo 'Cannot find pi-reader on PATH' >&2; exit 1; }}
# tmux may have been started under another Pi profile. Resolve relative
# overrides here, before the pane changes to the conversation folder.
set -- "PATH=$PATH" "HOME=$HOME" "$pi_reader" {args}
case "${{PI_CODING_AGENT_DIR:-}}" in
  '') ;;
  /*|'~'|'~/'*) set -- "PI_CODING_AGENT_DIR=$PI_CODING_AGENT_DIR" "$@" ;;
  *) set -- "PI_CODING_AGENT_DIR=$(pwd -P)/$PI_CODING_AGENT_DIR" "$@" ;;
esac
if [ -n "${{XDG_RUNTIME_DIR:-}}" ]; then
  set -- "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR" "$@"
else
  set -- "TMPDIR=${{TMPDIR:-/tmp}}" "$@"
fi
set -- env -u PI_CODING_AGENT_DIR -u XDG_RUNTIME_DIR "$@"
set -- sh -c 'umask 077; cd -- "$1" && shift && exec "$@"' _ {canon} "$@"
for arg do
  shift
  case "$arg" in *';') arg="${{arg%;}}\;" ;; esac
  set -- "$@" "$arg"
done
tmux new-session -d -n pi-reader -- "$@"
"#
    )
}

pub use platform::{reserve_pi_subscription, send_pi_prompt, subscribe_pi_messages};

pub fn unsubscribe_pi_messages(subscription_id: &str) -> Result<(), String> {
    host::cancel(subscription_id);
    platform::unsubscribe_pi_messages(subscription_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[cfg(unix)]
    #[test]
    fn model_discovery_loads_only_the_reader_extension_without_approval() {
        let script = format!(
            r#"pi() {{ printf '%s\n' "$PI_OFFLINE" "$@"; }}
{MODELS}"#
        );
        let output = std::process::Command::new("sh")
            .env("HOME", "/home/pi reader")
            .args(["-c", &script])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8(output.stdout)
                .unwrap()
                .lines()
                .collect::<Vec<_>>(),
            [
                "1",
                "--no-extensions",
                "--extension",
                "/home/pi reader/Tools/pi-nvim/extension.ts",
                "--no-approve",
                "--list-models",
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn launch_uses_the_discovery_profile_even_with_a_stale_tmux_environment() {
        let request = serde_json::from_value(json!({"folder":"/"})).unwrap();
        let reader = r#"printf '%s\n%s' "$HOME" "${PI_CODING_AGENT_DIR-unset}""#;
        let launch = launch_script("/", &request, &["sh", "-c", reader, "_"]);
        // Run the pane command under the profile saved by an older server.
        let script = format!(
            r#"{HOST_PATH}
tmux() {{
  while [ "$1" != -- ]; do shift; done
  shift
  HOME=/old PI_CODING_AGENT_DIR=/old/profile "$@"
}}
{launch}"#
        );
        let relative = std::env::current_dir().unwrap().join("profile");
        for (profile, expected) in [
            (None, "unset"),
            (Some("/custom profile"), "/custom profile"),
            (Some("profile"), relative.to_str().unwrap()),
        ] {
            let mut cmd = std::process::Command::new("sh");
            cmd.env("HOME", "/current")
                .env_remove("PI_CODING_AGENT_DIR");
            if let Some(profile) = profile {
                cmd.env("PI_CODING_AGENT_DIR", profile);
            }
            let output = cmd.args(["-c", &script]).output().unwrap();
            assert!(output.status.success(), "{:?}", output.stderr);
            assert_eq!(
                String::from_utf8(output.stdout).unwrap(),
                format!("/current\n{expected}")
            );
        }
    }

    #[test]
    fn parses_only_models_after_the_table_header() {
        let output = "ignore this preface even with six columns\n\
            provider  model  context max-out thinking images\n\
            openai   gpt-6.3-astra 272K 128K yes yes\n\
            too few columns\n\
            gateway  org/model 32K 4K no yes extra\n";
        assert_eq!(
            json!(parse_pi_models(output)),
            json!([
                {"provider":"openai", "id":"gpt-6.3-astra", "thinking":true},
                {"provider":"gateway", "id":"org/model", "thinking":false},
            ])
        );
        assert!(parse_pi_models("openai gpt-6.3-astra 272K 128K yes yes").is_empty());
    }

    #[test]
    fn validates_startup_arguments() {
        let mut request: EnsurePiSessionRequest =
            serde_json::from_value(json!({"folder":"~"})).unwrap();
        for folder in ["~", " ~/paper one ", "/", "/tmp/你好"] {
            request.folder = folder.into();
            request.validate().unwrap();
        }
        for folder in [
            "",
            "  ",
            "relative",
            "~user",
            "/tmp/\0",
            "/tmp/\n",
            "/tmp/\rfoo",
        ] {
            request.folder = folder.into();
            assert!(request.validate().is_err());
        }
        request.folder = "~/paper".into();
        request.provider = Some("openai".into());
        assert!(request.validate().is_err());
        for bad in ["", " ", "-flag", "a b", "a\tb", "a\x7f", " x", "x\n"] {
            request.provider = Some("openai".into());
            request.model = Some(bad.into());
            assert!(request.validate().is_err());
            request.provider = Some(bad.into());
            request.model = Some("org/model".into());
            assert!(request.validate().is_err());
        }
        request.provider = None;
        for level in ["off", "minimal", "low", "medium", "high", "xhigh", "max"] {
            request.thinking = Some(level.into());
            request.validate().unwrap();
        }
        request.thinking = Some("higher".into());
        assert!(request.validate().is_err());
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod platform {
    use super::PiSession;
    use serde::Deserialize;
    use serde_json::{json, Value};
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::fs::{self, Metadata};
    use std::io::{BufRead, BufReader, ErrorKind, Read as _, Write};
    use std::net::Shutdown;
    use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;

    const MAX_INFO_BYTES: u64 = 64 * 1024;
    const MAX_STREAM_EVENT_BYTES: usize = 4 * 1024 * 1024;
    const SOCKET_TIMEOUT: Duration = Duration::from_secs(2);

    static SUBSCRIPTIONS: OnceLock<Mutex<HashMap<String, Option<UnixStream>>>> = OnceLock::new();

    #[derive(Deserialize)]
    struct SocketResponse {
        ok: bool,
        error: Option<String>,
    }

    // Only a missing or refused local endpoint proves the reader is gone.
    pub(super) fn ping(runtimes: &[PathBuf], session: &PiSession) -> Result<bool, String> {
        let path = Path::new(&session.socket_path);
        validate_session_socket(runtimes, path)?;
        match UnixStream::connect(path) {
            Ok(stream) => send_connected_request(stream, &json!({"type":"ping"})).map(|()| true),
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
                Ok(false)
            }
            Err(e) => Err(format!("Cannot connect to Pi: {e}")),
        }
    }

    pub fn send_pi_prompt(socket_path: &str, message: &str) -> Result<(), String> {
        if message.trim().is_empty() {
            return Err("Prompt cannot be empty".to_string());
        }

        let socket_path = PathBuf::from(socket_path);
        validate_session_socket(&runtime_dirs(), &socket_path)?;
        send_request(
            &socket_path,
            &json!({ "type": "prompt", "message": message }),
        )
    }

    pub fn subscribe_pi_messages<F>(
        subscription_id: &str,
        socket_path: &str,
        on_event: F,
    ) -> Result<(), String>
    where
        F: FnMut(Value) -> Result<(), String>,
    {
        if subscription_id.trim().is_empty() {
            return Err("Subscription ID cannot be empty".to_string());
        }

        let result = (|| {
            let socket_path = PathBuf::from(socket_path);
            validate_session_socket(&runtime_dirs(), &socket_path)?;
            subscribe_request(subscription_id, &socket_path, on_event)
        })();
        if result.is_err() {
            let _ = unsubscribe_pi_messages(subscription_id);
        }
        result
    }

    pub fn reserve_pi_subscription(subscription_id: &str) -> Result<(), String> {
        if subscription_id.trim().is_empty() {
            return Err("Subscription ID cannot be empty".to_string());
        }
        let mut subscriptions = subscriptions()
            .lock()
            .map_err(|_| "Pi subscription registry is unavailable".to_string())?;
        if subscriptions.contains_key(subscription_id) {
            return Err("Pi subscription already exists".to_string());
        }
        subscriptions.insert(subscription_id.to_string(), None);
        Ok(())
    }

    pub fn unsubscribe_pi_messages(subscription_id: &str) -> Result<(), String> {
        let stream = subscriptions()
            .lock()
            .map_err(|_| "Pi subscription registry is unavailable".to_string())?
            .remove(subscription_id)
            .flatten();
        if let Some(stream) = stream {
            stream
                .shutdown(Shutdown::Both)
                .map_err(|error| format!("Cannot close Pi subscription: {error}"))?;
        }
        Ok(())
    }

    fn subscriptions() -> &'static Mutex<HashMap<String, Option<UnixStream>>> {
        SUBSCRIPTIONS.get_or_init(|| Mutex::new(HashMap::new()))
    }

    pub(super) fn subscribe_request<F>(
        subscription_id: &str,
        socket_path: &Path,
        mut on_event: F,
    ) -> Result<(), String>
    where
        F: FnMut(Value) -> Result<(), String>,
    {
        if !subscription_exists(subscription_id)? {
            return Ok(());
        }

        let result = subscribe_request_inner(subscription_id, socket_path, &mut on_event);
        let _ = unsubscribe_pi_messages(subscription_id);
        result
    }

    fn subscribe_request_inner<F>(
        subscription_id: &str,
        socket_path: &Path,
        on_event: &mut F,
    ) -> Result<(), String>
    where
        F: FnMut(Value) -> Result<(), String>,
    {
        let mut stream = UnixStream::connect(socket_path)
            .map_err(|error| format!("Cannot connect to Pi: {error}"))?;
        stream
            .set_read_timeout(Some(SOCKET_TIMEOUT))
            .map_err(|error| format!("Cannot configure Pi socket: {error}"))?;
        stream
            .set_write_timeout(Some(SOCKET_TIMEOUT))
            .map_err(|error| format!("Cannot configure Pi socket: {error}"))?;

        serde_json::to_writer(&mut stream, &json!({ "type": "subscribe" }))
            .map_err(|error| format!("Cannot encode Pi request: {error}"))?;
        stream
            .write_all(b"\n")
            .map_err(|error| format!("Cannot send request to Pi: {error}"))?;
        stream
            .flush()
            .map_err(|error| format!("Cannot flush request to Pi: {error}"))?;

        let cancel_stream = stream
            .try_clone()
            .map_err(|error| format!("Cannot prepare Pi subscription: {error}"))?;
        {
            let mut subscriptions = subscriptions()
                .lock()
                .map_err(|_| "Pi subscription registry is unavailable".to_string())?;
            let Some(slot) = subscriptions.get_mut(subscription_id) else {
                return Ok(());
            };
            *slot = Some(cancel_stream);
        }

        let mut reader = BufReader::new(stream);
        let mut response_line = String::new();
        let mut acknowledged = false;
        loop {
            response_line.clear();
            let bytes = match reader
                .by_ref()
                .take((MAX_STREAM_EVENT_BYTES + 1) as u64)
                .read_line(&mut response_line)
            {
                Ok(bytes) => bytes,
                Err(_) if !subscription_exists(subscription_id)? => return Ok(()),
                Err(error) => return Err(format!("Cannot read Pi response: {error}")),
            };
            if bytes == 0 {
                if !subscription_exists(subscription_id)? {
                    return Ok(());
                }
                return Err("Pi closed the response stream unexpectedly".to_string());
            }
            if response_line.len() > MAX_STREAM_EVENT_BYTES {
                return Err("Pi response event is too large".to_string());
            }

            let event: Value = serde_json::from_str(&response_line)
                .map_err(|error| format!("Pi returned invalid JSON: {error}"))?;
            if !acknowledged {
                let response: SocketResponse = serde_json::from_value(event)
                    .map_err(|error| format!("Pi returned an invalid acknowledgement: {error}"))?;
                if !response.ok {
                    return Err(response
                        .error
                        .unwrap_or_else(|| "Pi rejected the request".to_string()));
                }
                acknowledged = true;
                reader
                    .get_ref()
                    .set_read_timeout(None)
                    .map_err(|error| format!("Cannot configure Pi subscription: {error}"))?;
                on_event(json!({ "type": "subscribed" }))?;
                continue;
            }

            match event.get("type").and_then(Value::as_str) {
                Some("assistant") => on_event(event)?,
                Some("closed") => return Ok(()),
                Some("error") => {
                    return Err(event
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("Pi could not complete the request")
                        .to_string());
                }
                _ => return Err("Pi returned an unsupported response event".to_string()),
            }
        }
    }

    fn subscription_exists(subscription_id: &str) -> Result<bool, String> {
        Ok(subscriptions()
            .lock()
            .map_err(|_| "Pi subscription registry is unavailable".to_string())?
            .contains_key(subscription_id))
    }

    // Launch in the current environment's runtime. Readers started from a
    // desktop and a shell can use different directories on the same machine.
    pub(super) fn runtime_dirs() -> Vec<PathBuf> {
        let uid = current_uid();
        let fallback = std::env::temp_dir().join(format!("pi-nvim-{uid}"));
        if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR").filter(|value| !value.is_empty()) {
            return vec![PathBuf::from(xdg).join("pi-nvim"), fallback];
        }
        if cfg!(target_os = "linux") {
            vec![fallback, PathBuf::from(format!("/run/user/{uid}/pi-nvim"))]
        } else {
            vec![fallback]
        }
    }

    fn current_uid() -> u32 {
        // SAFETY: geteuid has no preconditions and does not dereference pointers.
        unsafe { libc::geteuid() }
    }

    fn trusted_owner(metadata: &Metadata) -> bool {
        metadata.uid() == current_uid()
    }

    fn info_path_for_socket(socket_path: &Path) -> PathBuf {
        let mut value: OsString = socket_path.as_os_str().to_owned();
        value.push(".info");
        PathBuf::from(value)
    }

    fn validate_session_socket(runtimes: &[PathBuf], socket_path: &Path) -> Result<(), String> {
        let runtime = runtimes
            .iter()
            .find(|root| socket_path.parent() == Some(root.join("sockets").as_path()))
            .ok_or("Pi socket is outside the session directories")?;
        for dir in [runtime.as_path(), &runtime.join("sockets")] {
            let meta = fs::symlink_metadata(dir)
                .map_err(|e| format!("Cannot inspect Pi directory: {e}"))?;
            if !meta.is_dir()
                || !trusted_owner(&meta)
                || (dir == runtime && meta.permissions().mode() & 0o077 != 0)
            {
                return Err("Untrusted Pi session directory".into());
            }
        }
        let info_path = info_path_for_socket(socket_path);
        let metadata = fs::symlink_metadata(&info_path)
            .map_err(|error| format!("Cannot inspect session metadata: {error}"))?;
        if !metadata.is_file() || !trusted_owner(&metadata) || metadata.len() > MAX_INFO_BYTES {
            return Err("Session metadata is not trusted".to_string());
        }

        let contents = fs::read_to_string(info_path)
            .map_err(|error| format!("Cannot read session metadata: {error}"))?;
        let info: PiSession = serde_json::from_str(&contents)
            .map_err(|error| format!("Invalid session metadata: {error}"))?;
        if Path::new(&info.socket_path) != socket_path {
            return Err("Pi session metadata does not match the selected socket".into());
        }
        let metadata = fs::symlink_metadata(socket_path)
            .map_err(|e| format!("Pi socket is unavailable: {e}"))?;
        if !metadata.file_type().is_socket() || !trusted_owner(&metadata) {
            return Err("Pi socket is not trusted".into());
        }
        Ok(())
    }

    pub(super) fn send_request(socket_path: &Path, request: &Value) -> Result<(), String> {
        let stream = UnixStream::connect(socket_path)
            .map_err(|error| format!("Cannot connect to Pi: {error}"))?;
        send_connected_request(stream, request)
    }

    fn send_connected_request(mut stream: UnixStream, request: &Value) -> Result<(), String> {
        stream
            .set_read_timeout(Some(SOCKET_TIMEOUT))
            .map_err(|error| format!("Cannot configure Pi socket: {error}"))?;
        stream
            .set_write_timeout(Some(SOCKET_TIMEOUT))
            .map_err(|error| format!("Cannot configure Pi socket: {error}"))?;

        serde_json::to_writer(&mut stream, request)
            .map_err(|error| format!("Cannot encode Pi request: {error}"))?;
        stream
            .write_all(b"\n")
            .map_err(|error| format!("Cannot send request to Pi: {error}"))?;
        stream
            .flush()
            .map_err(|error| format!("Cannot flush request to Pi: {error}"))?;

        let mut response_line = String::new();
        BufReader::new(stream)
            .read_line(&mut response_line)
            .map_err(|error| format!("Cannot read Pi response: {error}"))?;
        if response_line.is_empty() {
            return Err("Pi closed the socket without responding".to_string());
        }

        let response: SocketResponse = serde_json::from_str(&response_line)
            .map_err(|error| format!("Pi returned invalid JSON: {error}"))?;
        if !response.ok {
            return Err(response
                .error
                .unwrap_or_else(|| "Pi rejected the request".to_string()));
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::super::{host, EnsurePiSessionRequest};
        use super::*;
        use std::io::Read;
        use std::os::unix::net::UnixListener;
        use std::process::Command;
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::mpsc;
        use std::thread;
        use std::time::Instant;
        use std::time::{SystemTime, UNIX_EPOCH};

        static NEXT_ID: AtomicU64 = AtomicU64::new(0);

        fn test_runtime_dir() -> PathBuf {
            let timestamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock before Unix epoch")
                .as_nanos();
            PathBuf::from("/tmp").join(format!(
                "marginalia-pi-{}-{timestamp}-{}",
                std::process::id(),
                NEXT_ID.fetch_add(1, Ordering::Relaxed)
            ))
        }

        fn create_runtime() -> (PathBuf, PathBuf) {
            let runtime_dir = test_runtime_dir();
            let info_dir = runtime_dir.join("sockets");
            make_sockets(&info_dir);
            (runtime_dir, info_dir)
        }

        fn write_info(socket: &Path, cwd: &str, created_at: u64) {
            let info = json!({"socket_path": socket, "cwd": cwd, "pid": std::process::id(), "created_at": created_at});
            fs::write(info_path_for_socket(socket), info.to_string()).unwrap();
        }

        fn acknowledge_one(
            listener: UnixListener,
            expected_type: &'static str,
        ) -> thread::JoinHandle<()> {
            thread::spawn(move || {
                let (mut stream, _) = listener.accept().expect("accept client");
                let mut request = String::new();
                BufReader::new(stream.try_clone().expect("clone stream"))
                    .read_line(&mut request)
                    .expect("read request");
                let value: Value = serde_json::from_str(&request).expect("decode request");
                assert_eq!(value["type"], expected_type);
                stream
                    .write_all(b"{\"ok\":true}\n")
                    .expect("acknowledge request");
            })
        }

        struct TestHost {
            root: PathBuf,
            socket: String,
            job: host::Job,
        }

        impl TestHost {
            fn new() -> Self {
                let (root, _) = create_runtime();
                let socket = format!("pi-test-{}", NEXT_ID.fetch_add(1, Ordering::Relaxed));
                let job = host::reserve(&socket).unwrap();
                Self { root, socket, job }
            }

            fn tmux(&self, args: &[&str]) -> std::process::Output {
                Command::new("tmux")
                    .env("TMUX_TMPDIR", &self.root)
                    .args(["-L", &self.socket, "-f", "/dev/null"])
                    .args(args)
                    .output()
                    .unwrap()
            }

            fn setup(&self) -> String {
                format!("export XDG_RUNTIME_DIR={0} TMUX_TMPDIR={0} TMPDIR={0}\ntmux() {{ command tmux -L {1} -f /dev/null \"$@\"; }}\n",
                    super::super::shell_quote(self.root.to_str().unwrap()), self.socket)
            }

            fn request(&self) -> EnsurePiSessionRequest {
                EnsurePiSessionRequest {
                    reuse_only: false,
                    folder: self
                        .root
                        .join("reader's #1 $(false);")
                        .to_string_lossy()
                        .into_owned(),
                    provider: Some("openai".into()),
                    model: Some("org/model".into()),
                    thinking: Some("high".into()),
                }
            }

            fn runtimes(&self) -> [PathBuf; 2] {
                [
                    self.root.join("pi-nvim"),
                    self.root.join(format!("pi-nvim-{}", current_uid())),
                ]
            }

            fn capture(&self, script: &str) -> Result<String, String> {
                self.job.capture(
                    None,
                    &format!("{}{script}", self.setup()),
                    &mut std::io::empty(),
                )
            }

            fn discover(&self) -> Vec<PiSession> {
                host::discover(|script| self.capture(script), |s| ping(&self.runtimes(), s))
                    .unwrap()
            }

            fn ensure(
                &self,
                request: &EnsurePiSessionRequest,
                launcher: &[&str],
            ) -> Result<PiSession, String> {
                host::ensure_session(
                    true,
                    request,
                    launcher,
                    |script| self.capture(script),
                    |session| ping(&self.runtimes(), session),
                )
            }
        }

        impl Drop for TestHost {
            fn drop(&mut self) {
                let _ = self.tmux(&["kill-server"]);
                let _ = fs::remove_dir_all(&self.root);
            }
        }

        // A real Unix socket, but no Pi configuration, model access, or real tmux server.
        const FAKE_READER: &str = r#"
const fs = require('node:fs');
const dir = process.env.XDG_RUNTIME_DIR + '/pi-nvim/sockets';
fs.mkdirSync(dir, {recursive:true, mode:0o700});
const path = dir + '/pi-nvim-' + process.pid + '-1.sock';
fs.writeFileSync('args', JSON.stringify(process.argv.slice(1)));
require('node:net').createServer(s => s.once('data', data => {
  if (JSON.parse(data).type === 'ping') s.end('{"ok":true}\n');
})).listen(path, () => fs.writeFileSync(path + '.info', JSON.stringify({
  socket_path:path, cwd:process.cwd(), pid:process.pid, created_at:42
})));
"#;

        #[test]
        fn slow_local_reader_blocks_launch_and_can_be_reused_after_recovery() {
            let host = TestHost::new();
            let request = host.request();
            let sockets = host.root.join("pi-nvim/sockets");
            make_sockets(&sockets);
            let path = sockets.join("busy.sock");
            let listener = UnixListener::bind(&path).unwrap();
            write_info(&path, &request.folder, 1);
            let launcher = &["node", "-e", FAKE_READER, "--"];

            // Leave the first connection queued until the real read timeout expires.
            let error = host.ensure(&request, launcher).unwrap_err();
            assert!(
                error.contains("Cannot verify existing Pi session"),
                "{error}"
            );
            assert!(!Path::new(&request.folder).join("args").exists());
            drop(listener.accept().unwrap());

            let recovered = acknowledge_one(listener, "ping");
            let reused = host.ensure(&request, launcher).unwrap();
            recovered.join().unwrap();
            assert_eq!(Path::new(&reused.socket_path), path);

            // The closed listener leaves its socket and metadata behind.
            assert!(path.exists());
            assert_ne!(
                host.ensure(&request, launcher).unwrap().socket_path,
                reused.socket_path
            );
        }

        #[test]
        fn creates_launches_and_reuses_live_session_by_canonical_folder() {
            let host = TestHost::new();
            let mut request = host.request();
            assert!(!Path::new(&request.folder).exists());
            let result = host
                .ensure(&request, &["node", "-e", FAKE_READER, "--"])
                .unwrap();
            let folder = fs::canonicalize(&request.folder).unwrap();
            assert_eq!(Path::new(&result.cwd), folder);
            assert_eq!(
                serde_json::from_slice::<Value>(&fs::read(folder.join("args")).unwrap()).unwrap(),
                json!([
                    "--no-approve",
                    "--provider",
                    "openai",
                    "--model",
                    "org/model",
                    "--thinking",
                    "high"
                ])
            );
            let link = host.root.join("alias");
            std::os::unix::fs::symlink(folder, &link).unwrap();
            request.folder = link.to_string_lossy().into_owned();
            request.reuse_only = true;
            let reused = host.ensure(&request, &["/nonexistent/pi-reader"]).unwrap();
            assert_eq!(reused.socket_path, result.socket_path);
            assert_eq!(
                host.tmux(&["list-sessions", "-F", "#{session_attached}"])
                    .stdout,
                b"0\n"
            );
        }

        #[test]
        fn concurrent_openers_find_the_same_locked_reader() {
            let host = TestHost::new();
            let request = host.request();
            let (lock, _) = include_str!("../../../scripts/pi-reader")
                .split_once("\nexec pi ")
                .unwrap();
            let script = format!(
                "{lock}\nexec node -e {} -- \"$@\"",
                super::super::shell_quote(FAKE_READER)
            );
            let launcher = ["bash", "-c", &script, "_"];
            // Both clients have just scanned an empty folder.
            let empty = host
                .capture(&host::prepare_folder(&request.folder))
                .unwrap();
            let open = |job: &host::Job| {
                let mut initial = Some(empty.clone());
                host::ensure_session(
                    true,
                    &request,
                    &launcher,
                    |cmd| {
                        if let Some(scan) = initial.take() {
                            return Ok(scan);
                        }
                        job.capture(
                            None,
                            &format!("{}{cmd}", host.setup()),
                            &mut std::io::empty(),
                        )
                    },
                    |s| ping(&host.runtimes(), s),
                )
            };
            let other = host::reserve("other-reader-client").unwrap();
            let (a, b) = thread::scope(|scope| {
                let worker = scope.spawn(|| open(&other));
                (open(&host.job).unwrap(), worker.join().unwrap().unwrap())
            });
            assert_eq!(a.socket_path, b.socket_path);
            assert_eq!(host.discover().len(), 1);
        }

        #[test]
        fn cancellation_prevents_local_startup() {
            let host = TestHost::new();
            super::super::unsubscribe_pi_messages(&host.socket).unwrap();
            let request = host.request();
            assert!(host
                .ensure(&request, &["false"])
                .unwrap_err()
                .contains("cancelled"));
            assert!(!Path::new(&request.folder).exists());
        }

        #[test]
        fn cancellation_stops_waiting_and_leaves_the_detached_pane_alone() {
            let host = TestHost::new();
            let request = host.request();
            thread::scope(|scope| {
                let worker = scope.spawn(|| {
                    host.ensure(
                        &request,
                        &["/bin/sh", "-c", "touch ready; exec sleep 30", "_"],
                    )
                });
                let deadline = Instant::now() + Duration::from_secs(5);
                while !Path::new(&request.folder).join("ready").exists() {
                    assert!(
                        Instant::now() < deadline,
                        "tmux never launched the test reader"
                    );
                    thread::sleep(Duration::from_millis(20));
                }
                super::super::unsubscribe_pi_messages(&host.socket).unwrap();
                assert!(worker.join().unwrap().unwrap_err().contains("cancelled"));
                assert!(host.tmux(&["has-session"]).status.success());
            });
        }

        #[test]
        fn discovers_only_live_trusted_sessions() {
            let host = TestHost::new();
            let sockets = host.runtimes()[0].join("sockets");
            make_sockets(&sockets);
            let path = sockets.join("live.sock");
            let listener = UnixListener::bind(&path).unwrap();
            write_info(&path, "/work/paper", 20);
            write_info(&sockets.join("stale.sock"), "/work/paper", 30);
            let server = acknowledge_one(listener, "ping");
            let sessions = host.discover();
            assert_eq!(sessions.len(), 1);
            assert_eq!(Path::new(&sessions[0].socket_path), path);
            assert_eq!(sessions[0].cwd, "/work/paper");
            server.join().unwrap();
        }

        fn make_sockets(dir: &Path) {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .unwrap();
        }

        #[test]
        fn local_and_ssh_reuse_a_manual_reader_after_an_xdg_reader_starts() {
            let host = TestHost::new();
            let mut request = host.request();
            request.reuse_only = true;
            let runtimes = host.runtimes();
            let sockets = runtimes[1].join("sockets");
            make_sockets(&sockets);
            make_sockets(&runtimes[0].join("sockets"));
            let primary = runtimes[0].join("sockets/other.sock");
            let manual = sockets.join("manual.sock");
            let other = UnixListener::bind(&primary).unwrap();
            let listener = UnixListener::bind(&manual).unwrap();
            write_info(&primary, "/work/other", 10);
            write_info(&manual, &request.folder, 20);
            for local in [true, false] {
                // Execute the exact SSH command locally, including its shell quoting.
                let capture = |script: &str| {
                    if local {
                        return host.capture(script);
                    }
                    let cmd = host::ssh_command("example", None, script)?;
                    host.capture(cmd.get_args().last().unwrap().to_str().unwrap())
                };
                let probe = |s: &PiSession| ping(&runtimes, s);
                let a = acknowledge_one(other.try_clone().unwrap(), "ping");
                let b = acknowledge_one(listener.try_clone().unwrap(), "ping");
                let discovered = host::discover(capture, probe).unwrap();
                assert_eq!(discovered.len(), 2);
                assert_eq!(Path::new(&discovered[0].socket_path), manual);
                a.join().unwrap();
                b.join().unwrap();

                let open = |req| host::ensure_session(local, req, &["false"], capture, probe);
                let mut missing = host.request();
                missing.folder.push_str("-missing");
                missing.reuse_only = true;
                assert!(open(&missing)
                    .unwrap_err()
                    .contains("select an available model"));
                let ack = acknowledge_one(listener.try_clone().unwrap(), "ping");
                let result = open(&request).unwrap();
                ack.join().unwrap();
                assert_eq!(Path::new(&result.socket_path), manual);
            }
            validate_session_socket(&runtimes, &manual).unwrap();
            assert!(validate_session_socket(&runtimes[..1], &manual).is_err());
        }

        #[test]
        fn untrusted_runtime_cannot_hide_or_replace_a_verified_local_reader() {
            for invalid in [0, 1] {
                let host = TestHost::new();
                let request = host.request();
                let roots = host.runtimes();
                let [bad, good] = [&roots[invalid], &roots[1 - invalid]];
                for root in &roots {
                    make_sockets(&root.join("sockets"));
                }
                fs::set_permissions(bad, fs::Permissions::from_mode(0o755)).unwrap();
                let untrusted = bad.join("sockets/untrusted.sock");
                let _listener = UnixListener::bind(&untrusted).unwrap();
                write_info(&untrusted, &request.folder, 99);
                assert!(validate_session_socket(&roots, &untrusted).is_err());
                let live = good.join("sockets/live.sock");
                let listener = UnixListener::bind(&live).unwrap();
                write_info(&live, &request.folder, 10);
                let scan = acknowledge_one(listener.try_clone().unwrap(), "ping");
                assert_eq!(host.discover().len(), 1);
                scan.join().unwrap();
                let ping = acknowledge_one(listener, "ping");
                let result = host.ensure(&request, &["false"]).unwrap();
                ping.join().unwrap();
                assert_eq!(Path::new(&result.socket_path), live);
                if invalid == 0 {
                    let error = host.ensure(&request, &["false"]).unwrap_err();
                    assert!(error.contains("Untrusted Pi runtime"), "{error}");
                }
            }
        }

        #[test]
        fn sends_prompt_using_pi_nvim_protocol() {
            let (runtime_dir, info_dir) = create_runtime();
            let socket_path = info_dir.join("prompt.sock");
            let listener = UnixListener::bind(&socket_path).expect("bind prompt socket");
            write_info(&socket_path, "/work/paper", 10);

            let server = thread::spawn(move || {
                let (mut stream, _) = listener.accept().expect("accept client");
                let mut request = String::new();
                BufReader::new(stream.try_clone().expect("clone stream"))
                    .read_line(&mut request)
                    .expect("read request");
                let value: Value = serde_json::from_str(&request).expect("decode request");
                assert_eq!(
                    value,
                    json!({ "type": "prompt", "message": "中".repeat(28_000) })
                );
                stream
                    .write_all(b"{\"ok\":true}\n")
                    .expect("acknowledge request");
            });

            validate_session_socket(std::slice::from_ref(&runtime_dir), &socket_path)
                .expect("validate session");
            send_request(
                &socket_path,
                &json!({ "type": "prompt", "message": "中".repeat(28_000) }),
            )
            .expect("send prompt");

            server.join().expect("join server");
            fs::remove_dir_all(runtime_dir).expect("remove test runtime");
        }

        #[test]
        fn subscribes_to_assistant_messages_until_the_session_closes() {
            let socket_path = test_runtime_dir().join("stream.sock");
            fs::create_dir_all(socket_path.parent().expect("stream parent"))
                .expect("create stream parent");
            let listener = UnixListener::bind(&socket_path).expect("bind stream socket");
            let server = thread::spawn(move || {
                let (mut stream, _) = listener.accept().expect("accept client");
                let mut request = String::new();
                BufReader::new(stream.try_clone().expect("clone stream"))
                    .read_line(&mut request)
                    .expect("read request");
                let value: Value = serde_json::from_str(&request).expect("decode request");
                assert_eq!(value, json!({ "type": "subscribe" }));
                stream
                    .write_all(
                        b"{\"ok\":true,\"type\":\"subscribed\"}\n\
                          {\"type\":\"assistant\",\"content\":\"The answer\",\"timestamp\":42}\n\
                          {\"type\":\"closed\"}\n",
                    )
                    .expect("write subscription events");
            });

            let mut events = Vec::new();
            reserve_pi_subscription("test-subscription").expect("reserve subscription");
            subscribe_request("test-subscription", &socket_path, |event| {
                events.push(event);
                Ok(())
            })
            .expect("subscribe to messages");

            assert_eq!(
                events,
                vec![
                    json!({ "type": "subscribed" }),
                    json!({
                        "type": "assistant",
                        "content": "The answer",
                        "timestamp": 42,
                    }),
                ]
            );
            server.join().expect("join server");
            fs::remove_dir_all(socket_path.parent().expect("stream parent"))
                .expect("remove stream runtime");
        }

        #[test]
        fn unsubscribe_closes_an_active_subscription() {
            let socket_path = test_runtime_dir().join("unsubscribe.sock");
            fs::create_dir_all(socket_path.parent().expect("subscription parent"))
                .expect("create subscription parent");
            let listener = UnixListener::bind(&socket_path).expect("bind subscription socket");
            let server = thread::spawn(move || {
                let (mut stream, _) = listener.accept().expect("accept client");
                let mut request = String::new();
                BufReader::new(stream.try_clone().expect("clone stream"))
                    .read_line(&mut request)
                    .expect("read request");
                stream
                    .write_all(b"{\"ok\":true,\"type\":\"subscribed\"}\n")
                    .expect("acknowledge subscription");
                let mut byte = [0];
                assert_eq!(stream.read(&mut byte).expect("wait for disconnect"), 0);
            });

            let client_path = socket_path.clone();
            let (ready_tx, ready_rx) = mpsc::channel();
            let client = thread::spawn(move || {
                reserve_pi_subscription("cancel-subscription").expect("reserve subscription");
                subscribe_request("cancel-subscription", &client_path, |event| {
                    if event["type"] == "subscribed" {
                        ready_tx.send(()).expect("signal subscription readiness");
                    }
                    Ok(())
                })
            });

            ready_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("subscription became ready");
            unsubscribe_pi_messages("cancel-subscription").expect("unsubscribe");
            client
                .join()
                .expect("join subscription client")
                .expect("subscription stopped cleanly");
            server.join().expect("join server");
            fs::remove_dir_all(socket_path.parent().expect("subscription parent"))
                .expect("remove subscription runtime");
        }

        #[test]
        fn rejects_an_oversized_subscription_event_while_reading() {
            let socket_path = test_runtime_dir().join("oversized-stream.sock");
            fs::create_dir_all(socket_path.parent().expect("stream parent"))
                .expect("create stream parent");
            let listener = UnixListener::bind(&socket_path).expect("bind stream socket");
            let server = thread::spawn(move || {
                let (mut stream, _) = listener.accept().expect("accept client");
                let mut request = String::new();
                BufReader::new(stream.try_clone().expect("clone stream"))
                    .read_line(&mut request)
                    .expect("read request");
                stream
                    .write_all(b"{\"ok\":true,\"type\":\"subscribed\"}\n")
                    .expect("acknowledge subscription");
                let oversized = vec![b'x'; MAX_STREAM_EVENT_BYTES + 1];
                let _ = stream.write_all(&oversized);
            });

            reserve_pi_subscription("oversized-subscription").expect("reserve subscription");
            let error = subscribe_request("oversized-subscription", &socket_path, |_| Ok(()))
                .expect_err("reject oversized event");

            assert_eq!(error, "Pi response event is too large");
            server.join().expect("join server");
            fs::remove_dir_all(socket_path.parent().expect("stream parent"))
                .expect("remove stream runtime");
        }

        #[test]
        fn unsubscribe_before_the_worker_starts_cancels_the_subscription() {
            reserve_pi_subscription("cancel-before-worker").expect("reserve subscription");
            unsubscribe_pi_messages("cancel-before-worker").expect("cancel subscription");

            subscribe_request(
                "cancel-before-worker",
                Path::new("/unreachable/pi.sock"),
                |_| Ok(()),
            )
            .expect("skip cancelled subscription");
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod platform {
    use serde_json::Value;

    pub fn send_pi_prompt(_socket_path: &str, _message: &str) -> Result<(), String> {
        Err("The Pi bridge is supported only on Linux and macOS".to_string())
    }

    pub fn subscribe_pi_messages<F>(
        _subscription_id: &str,
        _socket_path: &str,
        _on_event: F,
    ) -> Result<(), String>
    where
        F: FnMut(Value) -> Result<(), String>,
    {
        Err("The Pi bridge is supported only on Linux and macOS".to_string())
    }

    pub fn reserve_pi_subscription(_subscription_id: &str) -> Result<(), String> {
        Err("The Pi bridge is supported only on Linux and macOS".to_string())
    }

    pub fn unsubscribe_pi_messages(_subscription_id: &str) -> Result<(), String> {
        Err("The Pi bridge is supported only on Linux and macOS".to_string())
    }
}

pub mod host {
    use super::{
        launch_script, parse_pi_models, shell_quote, EnsurePiSessionRequest, PiSession, HOST_PATH,
        MODELS,
    };
    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
    #[cfg(unix)]
    use std::os::unix::{fs::DirBuilderExt, process::CommandExt};
    use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
    use std::sync::{Arc, Mutex, OnceLock};

    const RUNTIME: &str = r#"set -eu
uid=$(id -u)
user_dir=/run/user/$uid
if [ "${local_host:-0}" = 0 ] && [ -z "${XDG_RUNTIME_DIR:-}" ] && [ -d "$user_dir" ] && [ -O "$user_dir" ] && [ -w "$user_dir" ]; then
  export XDG_RUNTIME_DIR=$user_dir
fi
fallback="${TMPDIR:-/tmp}/pi-nvim-$uid"
root="${XDG_RUNTIME_DIR:-}/pi-nvim"
if [ -z "${XDG_RUNTIME_DIR:-}" ]; then
  root=$fallback
  fallback=$user_dir/pi-nvim
fi
# BSD stat on macOS uses -f rather than -c.
case $(uname -s) in
  Darwin) owner_mode() { stat -f '%u:%Lp' "$1"; }; size() { stat -f %z "$1"; } ;;
  *) owner_mode() { stat -c '%u:%a' "$1"; }; size() { stat -c %s "$1"; } ;;
esac
trusted_dir() {
  [ -d "$root" ] && [ ! -L "$root" ] && [ "$(owner_mode "$root")" = "$uid:700" ] || return 1
  [ ! -L "$root/sockets" ] || return 1
  [ ! -e "$root/sockets" ] || { [ -d "$root/sockets" ] && [ -O "$root/sockets" ]; }
}
trusted_info() {
  [ -f "$1" ] && [ ! -L "$1" ] && [ -O "$1" ] && [ -S "${1%.info}" ] &&
    [ ! -L "${1%.info}" ] && [ -O "${1%.info}" ] && [ "$(size "$1")" -le 65536 ]
}
"#;
    // Manual readers may have started without XDG_RUNTIME_DIR before a managed
    // launch created the XDG socket directory. Both can hold live sessions.
    const SCAN: &str = r#"scan_root() {
  [ -d "$root/sockets" ] || return 0
  trusted_dir || { echo 'Skipping untrusted Pi runtime directory' >&2; return 0; }
  for file in "$root"/sockets/*.sock.info; do
    trusted_info "$file" || continue
    printf '\000'
    cat -- "$file" || continue
  done
}
scan_root
if [ "$root" != "$fallback" ]; then
  root=$fallback
  scan_root
fi"#;

    pub(super) fn prepare_folder(folder: &str) -> String {
        let folder = shell_quote(folder.trim());
        format!(
            r#"{RUNTIME}
target={folder}
case "$target" in
  '~') target=$HOME ;;
  '~/'*) target="$HOME/${{target#*/}}" ;;
esac
umask 077
mkdir -p -- "$target"
canon=$(cd -P -- "$target" && pwd -P)
printf '%s' "$canon"
{SCAN}"#
        )
    }

    // Open uses the same discovery as Refresh, restricted to this folder.
    // A failed ping is ambiguous, so never launch over a possibly busy reader.
    pub(super) fn ensure_session(
        local: bool,
        request: &EnsurePiSessionRequest,
        launcher: &[&str],
        mut capture: impl FnMut(&str) -> Result<String, String>,
        mut ping: impl FnMut(&PiSession) -> Result<bool, String>,
    ) -> Result<PiSession, String> {
        use std::time::{Duration, Instant};

        request.validate()?;
        let metadata = capture(&prepare_folder(&request.folder))?;
        let (canon, scan) = metadata.split_once('\0').unwrap_or((&metadata, ""));
        if !canon.starts_with('/') || canon.contains(['\r', '\n']) {
            return Err("Invalid canonical Pi folder".into());
        }
        let matches = |session: &PiSession| {
            session.cwd == canon
                || (local
                    && std::fs::canonicalize(&session.cwd).ok().as_deref()
                        == Some(std::path::Path::new(canon)))
        };
        let mut ping_error = None;
        for session in parse_sessions(scan).into_iter().filter(matches) {
            match ping(&session) {
                Ok(true) => return Ok(session),
                Ok(false) => continue,
                Err(error) if local || capture(&check_dead_session(&session))? != "dead" => {
                    ping_error = Some(error)
                }
                Err(_) => continue,
            }
        }
        if let Some(error) = ping_error {
            return Err(format!("Cannot verify existing Pi session: {error}"));
        }
        if request.reuse_only {
            return Err("No live Pi session in this folder. Refresh or select an available model to start one.".into());
        }

        let launch = launch_script(canon, request, launcher);
        capture(&format!(
            r#"{HOST_PATH}{RUNTIME}
if [ -L "$root" ] || {{ [ -e "$root" ] && ! trusted_dir; }}; then
  echo 'Untrusted Pi runtime directory' >&2
  exit 1
fi
{launch}"#
        ))?;

        // The wrapper holds the folder lock. Either this launch or another
        // opener can supply the live session, and we never launch a second time.
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(400));
            let sessions = discover(
                &mut capture,
                |s| if matches(s) { ping(s) } else { Ok(false) },
            )?;
            if let Some(session) = sessions.into_iter().next() {
                return Ok(session);
            }
        }
        Err("Timed out waiting for Pi. Check pi-reader on the host and refresh.".into())
    }

    fn check_dead_session(session: &PiSession) -> String {
        // Failure to reach the forwarded socket does not prove the reader died.
        // Require independent evidence on the host before starting a replacement.
        format!(
            "if [ ! -S {} ] || {{ [ -d /proc/self ] && [ ! -d /proc/{} ]; }}; then printf dead; fi",
            shell_quote(&session.socket_path),
            session.pid
        )
    }

    pub(super) fn discover(
        capture: impl FnOnce(&str) -> Result<String, String>,
        mut ping: impl FnMut(&PiSession) -> Result<bool, String>,
    ) -> Result<Vec<PiSession>, String> {
        let mut sessions = parse_sessions(&capture(&format!("{RUNTIME}{SCAN}"))?);
        sessions.retain(|s| matches!(ping(s), Ok(true)));
        Ok(sessions)
    }

    fn parse_sessions(metadata: &str) -> Vec<PiSession> {
        let mut sessions: Vec<PiSession> = metadata
            .split('\0')
            .filter_map(|entry| serde_json::from_str(entry).ok())
            .collect();
        sessions.sort_by_key(|s| std::cmp::Reverse(s.created_at));
        sessions
    }

    #[derive(Default)]
    struct State {
        cancelled: bool,
        child: Option<Child>,
    }
    type Jobs = Mutex<HashMap<String, Arc<Mutex<State>>>>;
    static JOBS: OnceLock<Jobs> = OnceLock::new();
    pub struct Job(String, Arc<Mutex<State>>);
    fn jobs() -> &'static Jobs {
        JOBS.get_or_init(Default::default)
    }
    pub fn reserve(id: &str) -> Result<Job, String> {
        let mut jobs = jobs().lock().map_err(|e| e.to_string())?;
        if id.is_empty() || jobs.contains_key(id) {
            return Err("Invalid or duplicate Pi operation ID".into());
        }
        let state = Arc::new(Mutex::new(State::default()));
        jobs.insert(id.into(), state.clone());
        Ok(Job(id.into(), state))
    }
    pub fn cancel(id: &str) {
        if let Some(state) = jobs().lock().unwrap().get(id) {
            let mut state = state.lock().unwrap();
            state.cancelled = true;
            if let Some(child) = state.child.as_mut() {
                stop(child);
            }
        }
    }
    fn stop(child: &mut Child) {
        #[cfg(unix)]
        // SAFETY: the child owns this process group; no pointers are used.
        unsafe {
            libc::kill(-(child.id() as i32), libc::SIGKILL);
        }
        let _ = child.kill();
    }
    impl Drop for Job {
        fn drop(&mut self) {
            cancel(&self.0);
            jobs().lock().unwrap().remove(&self.0);
            if let Some(mut child) = self.1.lock().unwrap().child.take() {
                let _ = child.wait();
            }
        }
    }
    pub(super) fn ssh_command(
        host: &str,
        forwarding: Option<&str>,
        script: &str,
    ) -> Result<Command, String> {
        if !host.starts_with(|c: char| c.is_ascii_alphanumeric())
            || !host
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
        {
            return Err("Invalid SSH host alias".into());
        }
        let mut command = Command::new("ssh");
        command.args([
            "-T",
            "-oBatchMode=yes",
            "-oConnectTimeout=10",
            "-oServerAliveInterval=15",
            "-oServerAliveCountMax=2",
            "-oControlPath=none",
            "-oControlMaster=no",
            "-oExitOnForwardFailure=yes",
        ]);
        if let Some(forwarding) = forwarding {
            command.args(["-L", forwarding]);
        }
        // Quote backslashes outside single quotes for both fish and POSIX shells.
        let script: String = script
            .chars()
            .map(|c| match c {
                '\'' => "'\\''".into(),
                '\\' => "'\\\\'".into(),
                _ => c.to_string(),
            })
            .collect();
        command.args(["--", host, &format!("sh -c '{script}'")]);
        Ok(command)
    }

    fn host_command(host: Option<&str>, script: &str) -> Result<Command, String> {
        if let Some(host) = host {
            return ssh_command(host, None, script);
        }
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", &format!("local_host=1\n{script}")]);
        Ok(cmd)
    }

    impl Job {
        fn directory(&self) -> std::path::PathBuf {
            let hash = format!("{:x}", Sha256::digest(self.0.as_bytes()));
            format!("/tmp/marginalia-{}-{}", std::process::id(), &hash[..16]).into()
        }
        fn execute<T>(
            &self,
            mut command: Command,
            tunnel: bool,
            work: impl FnOnce(ChildStdin, BufReader<ChildStdout>) -> Result<T, String>,
        ) -> Result<T, String> {
            let (input, output, error) = {
                let mut state = self.1.lock().unwrap();
                if state.cancelled {
                    return Err("Pi operation cancelled".into());
                }
                #[cfg(unix)]
                command.process_group(0);
                let mut child = command
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .map_err(|e| format!("Cannot run Pi host command: {e}"))?;
                let pipes = (
                    child.stdin.take().unwrap(),
                    child.stdout.take().unwrap(),
                    child.stderr.take().unwrap(),
                );
                state.child = Some(child);
                pipes
            };
            let errors = std::thread::spawn(move || {
                let mut text = String::new();
                let _ = error.take(8192).read_to_string(&mut text);
                text
            });
            let result = work(input, BufReader::new(output));
            if tunnel || result.is_err() {
                if let Some(child) = self.1.lock().unwrap().child.as_mut() {
                    stop(child);
                }
            }
            let status = {
                let mut state = self.1.lock().unwrap();
                let status = state
                    .child
                    .as_mut()
                    .unwrap()
                    .wait()
                    .map_err(|e| e.to_string())?;
                state.child.take();
                status
            };
            let stderr = errors.join().unwrap_or_default();
            if self.1.lock().unwrap().cancelled {
                return Err("Pi operation cancelled".into());
            }
            if !tunnel && !status.success() {
                return Err(format!("Pi host command failed: {}", stderr.trim()));
            }
            result.map_err(|error| format!("{error}. {}", stderr.trim()))
        }
        pub(super) fn capture(
            &self,
            host: Option<&str>,
            script: &str,
            source: &mut impl Read,
        ) -> Result<String, String> {
            self.execute(host_command(host, script)?, false, |mut input, output| {
                std::io::copy(source, &mut input).map_err(|e| e.to_string())?;
                drop(input);
                let mut text = String::new();
                output
                    .take(4 * 1024 * 1024 + 1)
                    .read_to_string(&mut text)
                    .map_err(|e| e.to_string())?;
                if text.len() > 4 * 1024 * 1024 {
                    return Err("Pi host output too large".into());
                }
                Ok(text)
            })
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        fn with_tunnel<T>(
            &self,
            host: &str,
            socket: &str,
            work: impl FnOnce(&std::path::Path) -> Result<T, String>,
        ) -> Result<T, String> {
            if !socket.starts_with('/') || socket.contains([':', '\n', '\r']) {
                return Err("Invalid remote socket path".into());
            }
            let path = self.directory().join("pi.sock");
            let forwarding = format!("{}:{socket}", path.display());
            let command =
                ssh_command(host, Some(&forwarding), "printf 'ready\\n'; cat >/dev/null")?;
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(self.directory())
                .map_err(|e| e.to_string())?;
            let result = self.execute(command, true, |_input, mut output| {
                let mut ready = String::new();
                output.read_line(&mut ready).map_err(|e| e.to_string())?;
                if ready != "ready\n" {
                    return Err("SSH tunnel failed to open".into());
                }
                work(&path)
            });
            let _ = std::fs::remove_dir_all(self.directory());
            result
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        fn relay(
            &self,
            host: &str,
            socket: &str,
            request: &Value,
            on_event: impl FnMut(Value) -> Result<(), String>,
        ) -> Result<(), String> {
            self.with_tunnel(host, socket, |path| {
                if request["type"] == "subscribe" {
                    super::platform::reserve_pi_subscription(&self.0)?;
                    super::platform::subscribe_request(&self.0, path, on_event)
                } else {
                    super::platform::send_request(path, request)
                }
            })
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        fn relay(
            &self,
            _: &str,
            _: &str,
            _: &Value,
            _: impl FnMut(Value) -> Result<(), String>,
        ) -> Result<(), String> {
            Err("SSH socket forwarding requires Linux or macOS".into())
        }

        fn ping(&self, host: Option<&str>, session: &PiSession) -> Result<bool, String> {
            if let Some(host) = host {
                self.relay(host, &session.socket_path, &json!({"type":"ping"}), |_| {
                    Ok(())
                })?;
                return Ok(true);
            }
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            return super::platform::ping(&super::platform::runtime_dirs(), session);
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            Err("Pi requires Linux or macOS".into())
        }

        pub fn run(
            self,
            host: Option<&str>,
            request: Value,
            on_event: impl FnMut(Value) -> Result<(), String>,
        ) -> Result<Value, String> {
            let capture = |script: &str| self.capture(host, script, &mut std::io::empty());
            let ping = |session: &PiSession| self.ping(host, session);
            match request["op"].as_str() {
                Some("relay") => {
                    self.relay(
                        host.ok_or("Missing SSH host")?,
                        request["socketPath"].as_str().ok_or("Missing Pi socket")?,
                        &request["request"],
                        on_event,
                    )?;
                    Ok(json!({"ok":true}))
                }
                Some("models") => {
                    let output = capture(&format!("{HOST_PATH}{MODELS}"))?;
                    Ok(json!(parse_pi_models(&output)))
                }
                Some("ensure") => {
                    let request = serde_json::from_value(request)
                        .map_err(|e| format!("Invalid Pi session request: {e}"))?;
                    Ok(json!(ensure_session(
                        host.is_none(),
                        &request,
                        &["pi-reader"],
                        capture,
                        ping,
                    )?))
                }
                Some("discover") => Ok(json!(discover(capture, ping)?)),
                Some("receive") if host.is_some() => {
                    let mut file =
                        std::fs::File::open(request["path"].as_str().ok_or("Missing PDF path")?)
                            .map_err(|e| e.to_string())?;
                    let mut hash = Sha256::new();
                    let mut buffer = [0; 65536];
                    loop {
                        if self.1.lock().unwrap().cancelled {
                            return Err("PDF preparation cancelled".into());
                        }
                        let count = file.read(&mut buffer).map_err(|e| e.to_string())?;
                        if count == 0 {
                            break;
                        }
                        hash.update(&buffer[..count]);
                    }
                    let digest = format!("{:x}", hash.finalize());
                    let setup = format!("set -eu; dir=\"$HOME/.cache/marginalia/pdfs\"; target=\"$dir/{digest}.pdf\";");
                    let verify = format!(
                        "[ \"$(sha256sum < \"$target\" | cut -d ' ' -f 1)\" = '{digest}' ]"
                    );
                    let cached = self.capture(host, &format!("{setup} if [ -f \"$target\" ] && {verify}; then printf '%s' \"$target\"; fi"), &mut std::io::empty())?;
                    if !cached.is_empty() {
                        return Ok(json!({"path":cached}));
                    }
                    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
                    let script = format!(
                        r#"{setup}
mkdir -p -m 700 -- "$dir"
temporary=$(mktemp "$dir/.upload-XXXXXXXX")
trap 'rm -f -- "$temporary"' EXIT HUP INT TERM
cat > "$temporary"
[ "$(sha256sum < "$temporary" | cut -d ' ' -f 1)" = '{digest}' ]
mv -f -- "$temporary" "$target"
printf '%s' "$target""#
                    );
                    let path = self.capture(host, &script, &mut file)?;
                    if path.is_empty() {
                        return Err("Missing remote PDF path".into());
                    }
                    Ok(json!({"path":path}))
                }
                _ => Err("Unsupported Pi host operation".into()),
            }
        }
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn rejects_host_options_and_shell_syntax() {
            for host in ["", "-oProxyCommand=x", "host;x", "user@host", "host\n"] {
                assert!(ssh_command(host, None, "true").is_err());
            }
            let command = ssh_command(
                "ubuntu-work",
                Some("/tmp/local.sock:/run/remote.sock"),
                "true",
            )
            .unwrap();
            let args: Vec<_> = command.get_args().collect();
            assert!(args.iter().any(|arg| *arg == "-oBatchMode=yes"));
            assert!(args
                .windows(2)
                .any(|args| args == ["-L", "/tmp/local.sock:/run/remote.sock"]));
            assert!(args.iter().any(|arg| *arg == "ubuntu-work"));
        }
        #[test]
        fn host_operations_validate_and_cancel_before_ssh() {
            for request in [
                json!({"op":"models"}),
                json!({"op":"discover"}),
                json!({"op":"ensure", "folder":"~/paper"}),
            ] {
                let job = reserve("invalid-host-ops").unwrap();
                assert!(job
                    .run(Some("-bad"), request.clone(), |_| Ok(()))
                    .unwrap_err()
                    .contains("alias"));
                let job = reserve("cancel-host-ops").unwrap();
                super::super::unsubscribe_pi_messages("cancel-host-ops").unwrap();
                assert!(job
                    .run(Some("example"), request, |_| Ok(()))
                    .unwrap_err()
                    .contains("cancelled"));
            }
            for request in [
                json!({"op":"ensure", "folder":"relative"}),
                json!({"op":"ensure", "folder":"~", "model":"-unsafe"}),
                json!({"op":"ensure", "folder":"~", "thinking":"bad"}),
            ] {
                let error = reserve("invalid-ensure")
                    .unwrap()
                    .run(Some("-bad"), request, |_| Ok(()))
                    .unwrap_err();
                assert!(!error.contains("alias"), "{error}");
            }
        }

        #[cfg(unix)]
        #[test]
        fn remote_shell_quotes_folder_and_launch_arguments_literally() {
            let request = EnsurePiSessionRequest {
                reuse_only: false,
                folder: "/tmp/a 'quoted' \\ $(false)".into(),
                provider: Some("a'b".into()),
                model: Some("org/m\\$(false);".into()),
                thinking: Some("max".into()),
            };
            let launch = launch_script(&request.folder, &request, &["sh"]);
            // Exercise both layers of quoting without contacting any SSH or tmux server.
            let script = format!(
                r#"{HOST_PATH}
tmux() {{ printf '%s\n' "$@"; }}
{launch}"#
            );
            let cmd = ssh_command("example", None, &script).unwrap();
            let remote = cmd.get_args().last().unwrap();
            let output = Command::new("sh").arg("-c").arg(remote).output().unwrap();
            assert!(output.status.success(), "{:?}", output.stderr);
            let stdout = String::from_utf8(output.stdout).unwrap();
            assert!(stdout.lines().any(|line| line == request.folder));
            assert!(stdout.contains(
                "--no-approve\n--provider\na'b\n--model\norg/m\\$(false)\\;\n--thinking\nmax\n"
            ));
        }

        #[cfg(target_os = "linux")]
        #[test]
        fn remote_folder_creation_and_reuse_follow_symlinks_before_parent_components() {
            let root = std::env::temp_dir().join(format!("marginalia-path-{}", std::process::id()));
            let work = root.join("work");
            let data = root.join("data");
            std::fs::create_dir_all(work.join("paper")).unwrap();
            std::fs::create_dir_all(data.join("sub")).unwrap();
            std::os::unix::fs::symlink(data.join("sub"), work.join("link")).unwrap();
            let script = prepare_folder(work.join("link/../paper").to_str().unwrap());
            let output = Command::new("sh")
                .env("XDG_RUNTIME_DIR", &root)
                .env("TMPDIR", &root)
                .args(["-c", &script])
                .output()
                .unwrap();
            assert!(output.status.success(), "{:?}", output.stderr);
            let created = std::fs::canonicalize(data.join("paper")).unwrap();
            assert_eq!(
                String::from_utf8(output.stdout).unwrap(),
                created.to_str().unwrap()
            );
            std::fs::remove_dir_all(root).unwrap();
        }

        fn paper_request() -> EnsurePiSessionRequest {
            serde_json::from_value(json!({"folder":"/work/paper"})).unwrap()
        }

        fn paper_metadata() -> String {
            json!({
                "socket_path": "/run/user/1000/pi-nvim/sockets/fresh.sock",
                "cwd": "/work/paper",
                "pid": 200,
                "created_at": 20,
            })
            .to_string()
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        #[test]
        fn closed_forward_after_readiness_does_not_replace_a_live_reader() {
            use std::os::unix::net::UnixListener;
            let job = reserve("forward-closed").unwrap();
            let dir = job.directory();
            std::fs::create_dir(&dir).unwrap();
            let path = dir.join("pi.sock");
            let listener = UnixListener::bind(&path).unwrap();
            let forward = std::thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                drop(stream);
            });
            let info = json!({"socket_path":path, "cwd":"/work/paper", "pid":std::process::id(), "created_at":10});
            let error = ensure_session(
                false,
                &paper_request(),
                &["pi-reader"],
                |script| {
                    if script.contains("if [ ! -S") {
                        let output = Command::new("sh").args(["-c", script]).output().unwrap();
                        assert!(output.status.success());
                        return Ok(String::from_utf8(output.stdout).unwrap());
                    }
                    assert!(!script.contains("tmux new-session"));
                    Ok(format!("/work/paper\0{info}"))
                },
                |_| {
                    super::super::platform::send_request(&path, &json!({"type":"ping"}))
                        .map(|()| true)
                },
            )
            .unwrap_err();
            forward.join().unwrap();
            std::fs::remove_dir_all(dir).unwrap();
            assert!(
                error.contains("Cannot verify existing Pi session"),
                "{error}"
            );
        }

        #[test]
        fn remote_open_launches_once_and_refreshes_until_a_live_reader_appears() {
            let mut launches = 0;
            let mut scans = 0;
            let dead = paper_metadata().replace("fresh.sock", "dead.sock");
            let result = ensure_session(
                false,
                &paper_request(),
                &["pi-reader"],
                |script| {
                    if script.contains("tmux new-session") {
                        launches += 1;
                    } else if script.contains("if [ ! -S") {
                        return Ok("dead".into());
                    } else if script.contains("mkdir -p") {
                        return Ok(format!("/work/paper\0{dead}"));
                    } else {
                        assert!(script.contains(SCAN));
                        scans += 1;
                        if scans == 2 {
                            return Ok(paper_metadata());
                        }
                    }
                    Ok(String::new())
                },
                |s| {
                    if s.socket_path.ends_with("fresh.sock") {
                        Ok(true)
                    } else {
                        Err("refused".into())
                    }
                },
            )
            .unwrap();
            assert_eq!(launches, 1);
            assert_eq!(scans, 2);
            assert!(result.socket_path.ends_with("fresh.sock"));
        }

        #[test]
        fn cancellation_stops_and_reaps_a_child() {
            let job = reserve("cancel-running-ssh").unwrap();
            let child = Command::new("sleep").arg("60").spawn().unwrap();
            job.1.lock().unwrap().child = Some(child);
            cancel("cancel-running-ssh");
            let mut state = job.1.lock().unwrap();
            let status = state.child.as_mut().unwrap().wait().unwrap();
            assert!(!status.success());
            drop(state);
            drop(job);
            assert!(!jobs().lock().unwrap().contains_key("cancel-running-ssh"));
        }
    }
}
