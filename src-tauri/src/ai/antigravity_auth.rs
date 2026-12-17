use crate::ai::cli::{
    apply_agy_workspace, apply_new_console, apply_no_window, ensure_agy_headless_settings,
};
use crate::ai::settings::{detect_provider, AiAuthResult, AiProvider, AiSettings};
use crate::error::{AppError, AppResult};
use crate::state::AppState;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

pub struct PendingAntigravityAuth {
    pub child: Child,
    pub stdin: ChildStdin,
    pub err_buf: std::sync::Arc<std::sync::Mutex<String>>,
}

fn extract_oauth_url(text: &str) -> Option<String> {
    for token in text.split_whitespace() {
        let clean = token.trim_matches(|c| "<>\"',".contains(c));
        if clean.starts_with("https://accounts.google.com/") {
            return Some(clean.to_string());
        }
        if clean.starts_with("https://") && clean.contains("oauth") {
            return Some(clean.to_string());
        }
    }
    if let Some(start) = text.find("https://accounts.google.com/") {
        let rest = &text[start..];
        let end = rest
            .find(|c: char| c.is_whitespace())
            .unwrap_or(rest.len());
        return Some(rest[..end].to_string());
    }
    None
}

fn looks_unauthenticated(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("authentication required")
        || lower.contains("authentication failed")
        || lower.contains("authentication timed out")
        || lower.contains("please visit the url to log in")
        || lower.contains("not signed in")
}

/// Timeout / erro de agente com sessão já válida (keyring ok).
fn looks_authenticated_session(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if looks_unauthenticated(&lower) {
        return false;
    }
    lower.contains("print_timeout")
        || lower.contains("print timeout")
        || lower.contains("deadline_exceeded")
        || lower.contains("agy_error")
}

fn resolve_agy_bin(settings: &AiSettings, cli_path: &str) -> AppResult<String> {
    let detect = detect_provider(AiProvider::Antigravity, cli_path);
    if !detect.found {
        return Err(AppError::Message(
            detect
                .error
                .unwrap_or_else(|| "CLI agy não encontrado.".into()),
        ));
    }
    Ok(detect
        .path
        .unwrap_or_else(|| settings.providers.antigravity.cli_path.clone()))
}

fn kill_pending(state: &AppState) {
    if let Some(mut prev) = state.pending_antigravity_auth.lock().take() {
        let _ = prev.child.kill();
        let _ = prev.child.wait();
    }
}

/// Abre `agy` interativo numa consola nova (fluxo oficial; não trava o Questlog).
pub fn start_antigravity_terminal_login(
    settings: &AiSettings,
    cli_path: &str,
) -> AppResult<AiAuthResult> {
    let bin = resolve_agy_bin(settings, cli_path)?;
    let mut cmd = Command::new(&bin);
    cmd.stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    apply_new_console(&mut cmd);
    cmd.spawn()
        .map_err(|e| AppError::Message(format!("Falha ao abrir terminal agy: {e}")))?;

    Ok(AiAuthResult {
        ok: true,
        mode: "cli-login".into(),
        detail: "Terminal aberto. Faça login na Google, cole o código no terminal se pedir, e depois clique em Verificar.".into(),
        auth_url: None,
    })
}

/// Inicia OAuth headless: abre o browser e deixa o processo aguardando o código (colar ou clipboard).
pub fn start_antigravity_oauth(
    state: &AppState,
    settings: &AiSettings,
    cli_path: &str,
) -> AppResult<AiAuthResult> {
    kill_pending(state);

    let bin = resolve_agy_bin(settings, cli_path)?;
    let mut cmd = Command::new(&bin);
    let settings = ensure_agy_headless_settings();
    cmd.arg("-p")
        .arg("Responda apenas: ok")
        .arg("--output-format")
        .arg("text")
        .arg("--print-timeout")
        .arg("60s")
        .arg("--effort")
        .arg("low")
        .arg("--settings")
        .arg(&settings)
        .arg("--mode")
        .arg("plan");
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    apply_no_window(&mut cmd);
    apply_agy_workspace(&mut cmd, &bin);

    let mut child = cmd
        .spawn()
        .map_err(|e| AppError::Message(format!("Falha ao iniciar agy: {e}")))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| AppError::from("stdin do agy indisponível"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| AppError::from("stderr do agy indisponível"))?;
    if let Some(stdout) = child.stdout.take() {
        thread::spawn(move || {
            let mut r = BufReader::new(stdout);
            let mut buf = String::new();
            while r.read_line(&mut buf).unwrap_or(0) > 0 {
                buf.clear();
            }
        });
    }

    let err_buf = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let err_buf_thread = err_buf.clone();
    let (tx, rx) = mpsc::channel::<Option<String>>();
    thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut line = String::new();
        let mut acc = String::new();
        let mut sent = false;
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    if let Ok(mut g) = err_buf_thread.lock() {
                        g.push_str(&line);
                    }
                    acc.push_str(&line);
                    if !sent {
                        if let Some(url) = extract_oauth_url(&acc) {
                            let _ = tx.send(Some(url));
                            sent = true;
                        }
                    }
                }
                Err(_) => break,
            }
        }
        if !sent {
            let _ = tx.send(extract_oauth_url(&acc));
        }
    });

    // Não bloqueia muito o UI: 4s chega para a URL na maioria dos casos.
    let auth_url = rx.recv_timeout(Duration::from_secs(4)).ok().flatten();

    if let Some(ref url) = auth_url {
        let _ = open::that(url);
    }

    *state.pending_antigravity_auth.lock() = Some(PendingAntigravityAuth {
        child,
        stdin,
        err_buf,
    });

    Ok(AiAuthResult {
        ok: true,
        mode: "oauth-code".into(),
        detail: if auth_url.is_some() {
            "Browser aberto. Na Google clique em Copiar — o Questlog detecta sozinho. Ou cole o código abaixo.".into()
        } else {
            "Login iniciado. Na Google clique em Copiar — o Questlog detecta sozinho.".into()
        },
        auth_url,
    })
}

/// Envia o código OAuth para o processo agy pendente.
pub fn complete_antigravity_oauth(state: &AppState, code: &str) -> AppResult<AiAuthResult> {
    let code = code.trim();
    if code.is_empty() {
        return Ok(AiAuthResult {
            ok: false,
            mode: "oauth-code".into(),
            detail: "Cole o código que a Google mostrou (ou clique em Copiar na página).".into(),
            auth_url: None,
        });
    }

    let mut pending = state
        .pending_antigravity_auth
        .lock()
        .take()
        .ok_or_else(|| {
            AppError::from(
                "Nenhum login em andamento. Clique em Abrir login, autentique na Google e copie o código.",
            )
        })?;

    // Código + newlines para aceitar prompts pós-login (tema/TOS) no modo headless.
    write!(pending.stdin, "{code}\n\n\n\n\n")
        .map_err(|e| AppError::Message(format!("Falha ao enviar código: {e}")))?;
    let _ = pending.stdin.flush();
    drop(pending.stdin);

    let started = Instant::now();
    let status = loop {
        if started.elapsed() > Duration::from_secs(25) {
            let _ = pending.child.kill();
            let _ = pending.child.wait();
            return Ok(AiAuthResult {
                ok: false,
                mode: "oauth-code".into(),
                detail: "Confirmando demorou demais. No 1º login use Abrir no terminal (tema/termos). Depois Verificar.".into(),
                auth_url: None,
            });
        }
        match pending.child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => thread::sleep(Duration::from_millis(60)),
            Err(e) => {
                return Err(AppError::Message(format!("Falha ao aguardar agy: {e}")));
            }
        }
    };

    let err = pending
        .err_buf
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    if status.success() && !looks_unauthenticated(&err) {
        return Ok(AiAuthResult {
            ok: true,
            mode: "oauth-code".into(),
            detail: "Antigravity autenticado com a Google.".into(),
            auth_url: None,
        });
    }

    Ok(AiAuthResult {
        ok: false,
        mode: "oauth-code".into(),
        detail: if err.trim().is_empty() {
            "Código enviado, mas a autenticação não confirmou. Clique em Verificar ou use Abrir no terminal.".into()
        } else {
            format!(
                "Login incompleto: {}",
                err.chars().take(220).collect::<String>()
            )
        },
        auth_url: None,
    })
}

/// Verifica login sem travar: aborta cedo se pedir autenticação.
pub fn check_antigravity_auth(settings: &AiSettings, cli_path: &str) -> AppResult<AiAuthResult> {
    let bin = resolve_agy_bin(settings, cli_path)?;
    let mut cmd = Command::new(&bin);
    let settings = ensure_agy_headless_settings();
    cmd.arg("-p")
        .arg("Responda apenas com a palavra: pong")
        .arg("--output-format")
        .arg("text")
        .arg("--print-timeout")
        .arg("45s")
        .arg("--effort")
        .arg("low")
        .arg("--settings")
        .arg(&settings)
        .arg("--mode")
        .arg("plan");
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    apply_no_window(&mut cmd);
    apply_agy_workspace(&mut cmd, &bin);

    let mut child = cmd
        .spawn()
        .map_err(|e| AppError::Message(format!("Falha ao testar agy: {e}")))?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let out_buf = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let err_buf = std::sync::Arc::new(std::sync::Mutex::new(String::new()));

    if let Some(out) = stdout {
        let buf = out_buf.clone();
        thread::spawn(move || {
            let mut r = BufReader::new(out);
            let mut line = String::new();
            while r.read_line(&mut line).unwrap_or(0) > 0 {
                if let Ok(mut g) = buf.lock() {
                    g.push_str(&line);
                }
                line.clear();
            }
        });
    }
    if let Some(err) = stderr {
        let buf = err_buf.clone();
        thread::spawn(move || {
            let mut r = BufReader::new(err);
            let mut line = String::new();
            while r.read_line(&mut line).unwrap_or(0) > 0 {
                if let Ok(mut g) = buf.lock() {
                    g.push_str(&line);
                }
                line.clear();
            }
        });
    }

    let started = Instant::now();
    loop {
        let out = out_buf.lock().map(|g| g.clone()).unwrap_or_default();
        let err = err_buf.lock().map(|g| g.clone()).unwrap_or_default();
        let combined = format!("{out}\n{err}");

        if looks_unauthenticated(&combined) || extract_oauth_url(&combined).is_some() {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(AiAuthResult {
                ok: false,
                mode: "cli".into(),
                detail: "Ainda sem login Google. Clique em Abrir login (ou Abrir no terminal).".into(),
                auth_url: None,
            });
        }

        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success()
                    || !out.trim().is_empty()
                    || looks_authenticated_session(&combined)
                {
                    return Ok(AiAuthResult {
                        ok: true,
                        mode: "cli".into(),
                        detail: "Antigravity autenticado.".into(),
                        auth_url: None,
                    });
                }
                return Ok(AiAuthResult {
                    ok: false,
                    mode: "cli".into(),
                    detail: format!(
                        "Não confirmou login: {}",
                        err.chars().take(200).collect::<String>()
                    ),
                    auth_url: None,
                });
            }
            Ok(None) => {
                if started.elapsed() > Duration::from_secs(14) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Ok(AiAuthResult {
                        ok: false,
                        mode: "cli".into(),
                        detail: "Verificação demorou demais. Tente Abrir no terminal e depois Verificar.".into(),
                        auth_url: None,
                    });
                }
                thread::sleep(Duration::from_millis(80));
            }
            Err(e) => {
                return Err(AppError::Message(format!("Falha ao testar agy: {e}")));
            }
        }
    }
}
