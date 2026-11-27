use std::fmt::Write as _;
#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::io::{self, BufRead as _, BufReader, Write as _};
#[cfg(unix)]
use std::os::unix::io::AsRawFd;
use std::sync::Arc;

use maestro_core::{ErrorCode, MaestroError, Profile, Result};
use maestro_jira::{
    ensure_work_profile, login_with, sanitize_for_display, sanitize_inline, validate_site,
    AuthKind, HttpTransport, JiraClient, JiraConfig, LoginOptions, UreqTransport,
};

use crate::args::JiraCommand;
use crate::paths::ConfigPaths;

/// Rendered output and exit code for `maestro --profile <p> jira ...`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JiraCmdOutput {
    pub exit_code: u8,
    pub stdout: String,
    pub stderr: String,
}

/// Login flag bundle passed to [`run_jira_login_with`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JiraLoginInput<'a> {
    pub email: Option<&'a str>,
    pub site: Option<&'a str>,
    pub scoped: bool,
    pub classic: bool,
    pub force: bool,
}

/// Executes any `maestro --profile <p> jira ...` subcommand using the real HTTPS transport.
pub fn run_jira(action: JiraCommand, profile: Profile, paths: &ConfigPaths) -> JiraCmdOutput {
    if let Err(err) = ensure_work_profile(profile) {
        return err_output(err);
    }

    match action {
        JiraCommand::Login {
            email,
            site,
            scoped,
            classic,
            force,
        } => {
            let existing = JiraConfig::load(&paths.config_root, profile).ok();
            let fallback_email = existing.as_ref().map(|c| c.email.clone());
            let resolved_email = match email.or(fallback_email) {
                Some(v) => v,
                None => match prompt_tty_line("Email de Jira: ") {
                    Ok(v) => v,
                    Err(err) => return err_output(err),
                },
            };
            let fallback_site = existing.as_ref().map(|c| c.site.clone());
            let resolved_site = match site.or(fallback_site) {
                Some(v) => v,
                None => match prompt_tty_line("Site de Jira (ej. example.atlassian.net): ") {
                    Ok(v) => v,
                    Err(err) => return err_output(err),
                },
            };

            let valid_site = match validate_site(resolved_site.trim()) {
                Ok(s) => s,
                Err(err) => return err_output(err),
            };
            let transport = match UreqTransport::for_site(&valid_site) {
                Ok(t) => Arc::new(t),
                Err(err) => return err_output(err),
            };

            run_jira_login_with(
                profile,
                paths,
                JiraLoginInput {
                    email: Some(resolved_email.trim()),
                    site: Some(&valid_site),
                    scoped,
                    classic,
                    force,
                },
                transport,
                read_token_from_tty_no_echo,
            )
        }
        JiraCommand::List { jql } => {
            let cfg = match JiraConfig::load(&paths.config_root, profile) {
                Ok(c) => c,
                Err(err) => return err_output(err),
            };
            let transport = Arc::new(UreqTransport::for_config(&cfg));
            run_jira_list_with(profile, paths, jql.as_deref(), transport)
        }
        JiraCommand::Show { key } => {
            let cfg = match JiraConfig::load(&paths.config_root, profile) {
                Ok(c) => c,
                Err(err) => return err_output(err),
            };
            let transport = Arc::new(UreqTransport::for_config(&cfg));
            run_jira_show_with(profile, paths, &key, transport)
        }
        JiraCommand::Fields => {
            let cfg = match JiraConfig::load(&paths.config_root, profile) {
                Ok(c) => c,
                Err(err) => return err_output(err),
            };
            let transport = Arc::new(UreqTransport::for_config(&cfg));
            run_jira_fields_with(profile, paths, transport)
        }
    }
}

/// Runs `jira login` with injectable transport and token reader (never prints the token).
pub fn run_jira_login_with<F>(
    profile: Profile,
    paths: &ConfigPaths,
    input: JiraLoginInput<'_>,
    transport: Arc<dyn HttpTransport>,
    token_reader: F,
) -> JiraCmdOutput
where
    F: FnOnce() -> Result<String>,
{
    if let Err(err) = ensure_work_profile(profile) {
        return err_output(err);
    }
    if input.scoped && input.classic {
        return err_output(MaestroError::new(
            ErrorCode::ConfigInvalid,
            "no se puede usar --scoped y --classic al mismo tiempo",
        ));
    }

    let existing = JiraConfig::load(&paths.config_root, profile).ok();
    let email = match input
        .email
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| existing.as_ref().map(|c| c.email.clone()))
    {
        Some(v) => v,
        None => {
            return err_output(MaestroError::new(
                ErrorCode::ConfigInvalid,
                "falta --email para jira login",
            ));
        }
    };
    let site = match input
        .site
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| existing.as_ref().map(|c| c.site.clone()))
    {
        Some(v) => v,
        None => {
            return err_output(MaestroError::new(
                ErrorCode::ConfigInvalid,
                "falta --site para jira login",
            ));
        }
    };

    let auth = if input.classic {
        AuthKind::Classic
    } else {
        AuthKind::Scoped
    };

    let opts = LoginOptions {
        email,
        site: site.clone(),
        auth,
        projects: None,
        force: input.force,
    };

    match login_with(&paths.config_root, &opts, transport.as_ref(), token_reader) {
        Ok(res) => {
            let mut stdout = String::new();
            let auth_str = res.auth.as_str();
            match res.cloud_id {
                Some(ref cid) => {
                    let _ = writeln!(
                        stdout,
                        "Jira login ok ({auth_str}, site: {site}, cloud_id: {cid})"
                    );
                }
                None => {
                    let _ = writeln!(stdout, "Jira login ok ({auth_str}, site: {site})");
                }
            }
            let _ = writeln!(stdout, "config: {}", res.config_path.display());
            let _ = writeln!(stdout, "token: {}", res.token_path.display());
            JiraCmdOutput {
                exit_code: 0,
                stdout,
                stderr: String::new(),
            }
        }
        Err(err) => err_output(err),
    }
}

/// Runs `jira list [--jql Q]` with an injectable transport.
pub fn run_jira_list_with(
    profile: Profile,
    paths: &ConfigPaths,
    jql: Option<&str>,
    transport: Arc<dyn HttpTransport>,
) -> JiraCmdOutput {
    let client = match load_client(profile, paths, transport) {
        Ok(c) => c,
        Err(err) => return err_output(err),
    };

    let issues = match jql {
        Some(q) => client.search(q),
        None => client.search_default(),
    };

    match issues {
        Ok(items) => {
            let mut stdout = String::new();
            if items.is_empty() {
                stdout.push_str("(sin tickets)\n");
            } else {
                for item in &items {
                    let _ = writeln!(
                        stdout,
                        "{}\t{}\t{}\t{}\t{}\t{}",
                        display_cell(&item.key),
                        display_cell(&item.kind),
                        display_cell(&item.status),
                        display_cell(&item.priority),
                        display_cell(&item.summary),
                        display_cell(&item.updated),
                    );
                }
            }
            JiraCmdOutput {
                exit_code: 0,
                stdout,
                stderr: String::new(),
            }
        }
        Err(err) => err_output(err),
    }
}

/// Runs `jira show KEY` with an injectable transport, stripping ANSI/control sequences.
pub fn run_jira_show_with(
    profile: Profile,
    paths: &ConfigPaths,
    key: &str,
    transport: Arc<dyn HttpTransport>,
) -> JiraCmdOutput {
    let client = match load_client(profile, paths, transport) {
        Ok(c) => c,
        Err(err) => return err_output(err),
    };

    match client.issue(key) {
        Ok(issue) => {
            let key_clean = sanitize_inline(&issue.key);
            let summary_clean = sanitize_inline(&issue.summary);
            let desc_clean = sanitize_for_display(&issue.description_md);

            let mut stdout = format!("{key_clean}: {summary_clean}\n");
            if !desc_clean.trim().is_empty() {
                let _ = write!(stdout, "\n{}\n", desc_clean.trim());
            }
            if let Some(ref ac) = issue.acceptance_md {
                let ac_clean = sanitize_for_display(ac);
                if !ac_clean.trim().is_empty() {
                    let _ = write!(stdout, "\nCriterios de aceptación:\n{}\n", ac_clean.trim());
                }
            }

            JiraCmdOutput {
                exit_code: 0,
                stdout,
                stderr: String::new(),
            }
        }
        Err(err) => err_output(err),
    }
}

/// Runs `jira fields` with an injectable transport, listing fields matching `criterio|acceptance`.
pub fn run_jira_fields_with(
    profile: Profile,
    paths: &ConfigPaths,
    transport: Arc<dyn HttpTransport>,
) -> JiraCmdOutput {
    let client = match load_client(profile, paths, transport) {
        Ok(c) => c,
        Err(err) => return err_output(err),
    };

    match client.acceptance_fields() {
        Ok(fields) => {
            let mut stdout = String::new();
            if fields.is_empty() {
                stdout.push_str("(sin campos que coincidan con criterio|acceptance)\n");
            } else {
                for field in &fields {
                    let _ = writeln!(
                        stdout,
                        "{}\t{}",
                        sanitize_inline(&field.id),
                        sanitize_inline(&field.name),
                    );
                }
            }
            JiraCmdOutput {
                exit_code: 0,
                stdout,
                stderr: String::new(),
            }
        }
        Err(err) => err_output(err),
    }
}

fn load_client(
    profile: Profile,
    paths: &ConfigPaths,
    transport: Arc<dyn HttpTransport>,
) -> Result<JiraClient> {
    ensure_work_profile(profile)?;
    let cfg = JiraConfig::load(&paths.config_root, profile)?;
    let token = cfg.read_token()?;
    Ok(JiraClient::with_transport(cfg, token, transport))
}

fn display_cell(raw: &str) -> String {
    let clean = sanitize_inline(raw);
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        "-".to_string()
    } else {
        trimmed.to_string()
    }
}

fn err_output(err: MaestroError) -> JiraCmdOutput {
    let exit_code = match err.code {
        ErrorCode::ConfigInvalid | ErrorCode::WorkflowInvalid => 2,
        _ => 1,
    };
    JiraCmdOutput {
        exit_code,
        stdout: String::new(),
        stderr: format!("error: {err}\n"),
    }
}

fn prompt_tty_line(prompt: &str) -> Result<String> {
    #[cfg(unix)]
    {
        if is_tty_fd(libc::STDIN_FILENO) {
            let mut stderr = io::stderr().lock();
            let _ = write!(stderr, "{prompt}");
            let _ = stderr.flush();
            drop(stderr);

            let mut line = String::new();
            io::stdin().lock().read_line(&mut line).map_err(|err| {
                MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    format!("no se pudo leer desde la terminal: {err}"),
                )
            })?;
            return Ok(line.trim().to_string());
        }

        if let Ok(tty) = fs::File::open("/dev/tty") {
            if is_tty_fd(tty.as_raw_fd()) {
                let mut stderr = io::stderr().lock();
                let _ = write!(stderr, "{prompt}");
                let _ = stderr.flush();
                drop(stderr);

                let mut line = String::new();
                BufReader::new(&tty).read_line(&mut line).map_err(|err| {
                    MaestroError::new(
                        ErrorCode::ConfigInvalid,
                        format!("no se pudo leer desde /dev/tty: {err}"),
                    )
                })?;
                return Ok(line.trim().to_string());
            }
        }

        Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            "jira login requiere --email y --site cuando no hay terminal interactiva",
        ))
    }
    #[cfg(not(unix))]
    {
        let _ = prompt;
        Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            "jira login interactivo solo está soportado en Unix",
        ))
    }
}

/// Reads the Jira API token directly from the controlling tty with `ECHO` disabled via `termios`.
fn read_token_from_tty_no_echo() -> Result<String> {
    #[cfg(unix)]
    {
        if is_tty_fd(libc::STDIN_FILENO) {
            let mut stderr = io::stderr().lock();
            let _ = write!(stderr, "Jira API token: ");
            let _ = stderr.flush();
            drop(stderr);

            let guard = EchoGuard::disable_echo(libc::STDIN_FILENO).map_err(|err| {
                MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    format!("no se pudo desactivar el eco de la terminal: {err}"),
                )
            })?;
            let mut line = String::new();
            let read_res = io::stdin().lock().read_line(&mut line);
            drop(guard);

            let mut stderr = io::stderr().lock();
            let _ = writeln!(stderr);
            drop(stderr);

            read_res.map_err(|err| {
                MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    format!("no se pudo leer el token desde la terminal: {err}"),
                )
            })?;
            return Ok(line);
        }

        if let Ok(tty) = fs::File::open("/dev/tty") {
            let fd = tty.as_raw_fd();
            if is_tty_fd(fd) {
                let mut stderr = io::stderr().lock();
                let _ = write!(stderr, "Jira API token: ");
                let _ = stderr.flush();
                drop(stderr);

                let guard = EchoGuard::disable_echo(fd).map_err(|err| {
                    MaestroError::new(
                        ErrorCode::ConfigInvalid,
                        format!("no se pudo desactivar el eco en /dev/tty: {err}"),
                    )
                })?;
                let mut line = String::new();
                let read_res = BufReader::new(&tty).read_line(&mut line);
                drop(guard);

                let mut stderr = io::stderr().lock();
                let _ = writeln!(stderr);
                drop(stderr);

                read_res.map_err(|err| {
                    MaestroError::new(
                        ErrorCode::ConfigInvalid,
                        format!("no se pudo leer el token desde /dev/tty: {err}"),
                    )
                })?;
                return Ok(line);
            }
        }

        Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            "jira login requiere una terminal interactiva (tty) para ingresar el token sin eco",
        ))
    }
    #[cfg(not(unix))]
    {
        Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            "la lectura de token sin eco solo está soportada en Unix",
        ))
    }
}

#[cfg(unix)]
fn is_tty_fd(fd: libc::c_int) -> bool {
    // SAFETY: `isatty` is safe for any integer fd and returns 1 only when `fd` refers to a tty.
    unsafe { libc::isatty(fd) == 1 }
}

#[cfg(unix)]
struct EchoGuard {
    fd: libc::c_int,
    original: libc::termios,
}

#[cfg(unix)]
impl EchoGuard {
    fn disable_echo(fd: libc::c_int) -> io::Result<Self> {
        let mut orig = std::mem::MaybeUninit::<libc::termios>::zeroed();
        // SAFETY: `fd` is an open tty descriptor and `orig` points to writable `termios` storage.
        let rc = unsafe { libc::tcgetattr(fd, orig.as_mut_ptr()) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `tcgetattr` succeeded and initialized `orig`.
        let original = unsafe { orig.assume_init() };
        let mut no_echo = original;
        no_echo.c_lflag &= !libc::ECHO;
        // SAFETY: `no_echo` is a valid `termios` structure derived from `original`.
        let set_rc = unsafe { libc::tcsetattr(fd, libc::TCSANOW, &no_echo) };
        if set_rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { fd, original })
    }
}

#[cfg(unix)]
impl Drop for EchoGuard {
    fn drop(&mut self) {
        // SAFETY: restores the original `termios` state on the still-open tty descriptor.
        let _ = unsafe { libc::tcsetattr(self.fd, libc::TCSANOW, &self.original) };
    }
}
