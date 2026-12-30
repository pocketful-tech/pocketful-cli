//! login / logout / whoami / profile / config / doctor / api / completion

use crate::app::{App, prompt_line, prompt_secret};
use crate::cli::{ApiArgs, ConfigCmd, LoginArgs, ProfileCmd};
use crate::config::{self, config_path};
use crate::error::{Error, Result};
use crate::http::Opts;
use crate::out::{Style, col};
use crate::planner::Plan;
use crate::util::s;
use serde_json::{Value, json};
use std::io::{IsTerminal, Read};
use std::time::{Duration, Instant};

const PIN_QUESTION_ID: &str = "22";

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

fn ubuntu() -> Opts {
    Opts { headers: vec![("P-Platform".into(), "ubuntu".into())], ..Default::default() }
}

/// Successful credential step (login / OTP): what comes next.
enum Next {
    Mpin { login_id: String, name: String, twofa_token: String, twofa_type: String },
    SetMpin { login_id: String, name: String, auth_token: String, twofa_type: String },
}

fn after_credential(data: &Value, fallback_id: &str) -> Result<Next> {
    if data.get("resetPassword").and_then(Value::as_bool) == Some(true) {
        return Err(Error::hinted("PasswordExpired", "Password expired", "pf login --forgot-password"));
    }
    let tf = data.get("twofa").cloned().unwrap_or(Value::Null);
    let mut login_id = s(data.get("loginId"));
    if login_id.is_empty() {
        login_id = fallback_id.to_string();
    }
    let login_id = login_id.to_ascii_uppercase();
    let name = s(data.get("name"));
    let mut twofa_type = s(tf.get("type"));
    if twofa_type.is_empty() {
        twofa_type = "PIN".into();
    }
    if data.get("resetTwoFa").and_then(Value::as_bool) == Some(true) {
        let t = s(data.get("authToken"));
        let t = t.strip_prefix("Bearer ").unwrap_or(&t).trim().to_string();
        return Ok(Next::SetMpin { login_id, name, auth_token: t, twofa_type });
    }
    Ok(Next::Mpin { login_id, name, twofa_token: s(tf.get("twoFaToken")), twofa_type })
}

fn valid_pin(p: &str) -> bool {
    p.len() == 4 && p.chars().all(|c| c.is_ascii_digit())
}

pub fn login(app: &mut App, a: LoginArgs) -> Result<()> {
    let interactive = std::io::stdin().is_terminal();
    if a.qr {
        return qr_login(app, a.read_only);
    }
    if a.token_stdin {
        let Some(id) = a.id.clone() else { return Err(Error::usage("--token-stdin needs --id <client id>")) };
        let mut t = String::new();
        std::io::stdin().read_to_string(&mut t)?;
        let t = t.trim();
        let t = t.strip_prefix("Bearer ").unwrap_or(t).trim().to_string();
        if t.is_empty() {
            return Err(Error::usage("No token on stdin"));
        }
        return finish_login(app, &t, &id.to_ascii_uppercase(), "", None, a.read_only, true);
    }

    let id = match (&a.id, a.from_env) {
        (Some(i), _) => i.trim().to_string(),
        (None, true) => env("POCKETFUL_ID").ok_or_else(|| Error::usage("POCKETFUL_ID is not set"))?,
        (None, false) => prompt_line("Client ID or email")?,
    };
    if id.is_empty() {
        return Err(Error::usage("Client ID or email is required"));
    }
    let is_email = id.contains('@');
    let pending = if is_email { id.clone() } else { id.to_ascii_uppercase() };
    app.api().set_session(None, Some(pending.clone()));

    if a.forgot_password || a.unblock {
        let email = if is_email { id.clone() } else { prompt_line("Registered email")? };
        let pan = prompt_line("PAN")?.to_ascii_uppercase();
        if a.forgot_password {
            app.api().post_with("v2/authapis/forgotPassword", &json!({"emailId": email, "pan": pan}), ubuntu())?;
            app.out.success("Reset password link sent to your registered email.");
        } else {
            app.api().post("v2/authapis/unblockUser", &json!({"emailId": email, "pan": pan}))?;
            app.out.success("Account unblocked. Log in again.");
        }
        return Ok(());
    }
    if a.forgot_mpin {
        if is_email {
            return Err(Error::usage("--forgot-mpin needs your client id (not the email)"));
        }
        let pan = prompt_line("PAN")?.to_ascii_uppercase();
        app.api().post_with("v1/authapis/forgetResetTwoFa", &json!({"clientId": pending, "pan": pan}), ubuntu())?;
        app.out.success("PAN verified. Run `pf login` to set a new MPIN.");
        return Ok(());
    }

    // Identify.
    let mut q = Opts::default().q("_t", crate::util::now_ms());
    q = if is_email { q.q("emailId", &id) } else { q.q("clientId", &pending) };
    let status = app.api().get("v1/userDetails/getClientStatus", q)?;
    if crate::util::num(status.get("userStatus")) as i64 != 1 {
        return Err(Error::hinted("NotRegistered", format!("No active Pocketful account for {id}"), "check the id, or sign up in the Pocketful app"));
    }

    let next = if a.otp {
        if !is_email {
            return Err(Error::usage("--otp signs in with your registered email: pf login --otp --id you@example.com"));
        }
        let d = app.api().post_with("v3/authapis/loginByEmailOtp", &json!({"email": id}), Opts::login())?;
        let reference = s(d.get("referenceToken"));
        if reference.is_empty() {
            let alert = s(d.get("alert"));
            return Err(Error::other("ApiError", if alert.is_empty() { "Could not send the OTP".into() } else { alert }));
        }
        app.out.info(&format!("OTP sent to {id}"));
        let otp = prompt_line("OTP")?;
        let d = app.api().post_with("v2/authapis/validateLoginOtp", &json!({"otp": otp, "referenceToken": reference}), Opts::login())?;
        after_credential(&d, &id)?
    } else {
        let password = match (a.from_env, env("POCKETFUL_PASSWORD")) {
            (true, Some(p)) => p,
            (true, None) => return Err(Error::usage("POCKETFUL_PASSWORD is not set")),
            _ if !interactive => return Err(Error::usage_hint("Password needed", "use --qr, --from-env or --token-stdin when not on a terminal")),
            _ => prompt_secret("Password")?,
        };
        let d = app.api().post_with("v2/authapis/login", &json!({"id": id, "secret": password}), Opts::login())?;
        drop(password);
        after_credential(&d, &id)?
    };

    let email = if is_email { Some(id.clone()) } else { None };
    match next {
        Next::Mpin { login_id, name, twofa_token, twofa_type } => {
            if twofa_token.is_empty() {
                return Err(Error::other("ApiError", "Login did not return a 2FA challenge"));
            }
            app.api().set_session(None, Some(login_id.clone()));
            let pin = match (a.from_env, env("POCKETFUL_MPIN")) {
                (true, Some(p)) => p,
                (true, None) => return Err(Error::usage("POCKETFUL_MPIN is not set")),
                _ => prompt_secret("MPIN")?,
            };
            let body = json!({"loginId": login_id, "twofa": [{"answer": pin, "questionId": PIN_QUESTION_ID}], "twofaToken": twofa_token, "deviceType": "mobile", "type": twofa_type});
            let d = app.api().post_with("v2/authapis/validateTwofa", &body, Opts::login())?;
            let t = s(d.get("authToken"));
            let t = t.strip_prefix("Bearer ").unwrap_or(&t).trim().to_string();
            if t.is_empty() {
                return Err(Error::other("ApiError", "Login failed (no token returned)"));
            }
            finish_login(app, &t, &login_id, &name, email, a.read_only, false)
        }
        Next::SetMpin { login_id, name, auth_token, twofa_type } => {
            app.out.info("Set a new 4-digit MPIN for this account.");
            let pin = prompt_secret("New MPIN")?;
            if !valid_pin(&pin) {
                return Err(Error::usage("The MPIN must be 4 digits"));
            }
            if prompt_secret("Repeat MPIN")? != pin {
                return Err(Error::usage("The MPINs do not match"));
            }
            app.api().set_session(None, Some(login_id.clone()));
            let opts = Opts { headers: vec![("Authorization".into(), format!("Bearer {auth_token}"))], ..Default::default() };
            app.api().post_with("v1/authapis/setTwoFaPin", &json!({"loginId": login_id, "pin": pin, "twoFaType": "PIN", "type": twofa_type}), opts)?;
            finish_login(app, &auth_token, &login_id, &name, email, a.read_only, false)
        }
    }
}

fn qr_login(app: &mut App, read_only: bool) -> Result<()> {
    let url = app.qr_url();
    let ansi = app.out.err_color;
    let out = app.out.clone();
    app.out.info("Open the Pocketful app and scan this code (Profile > Scan QR).");
    let mut first = true;
    let approved = crate::qr::login(&url, ansi, Duration::from_secs(300), |art, path| {
        if !first && art.is_some() && std::io::stderr().is_terminal() {
            out.info("\x1b[2J\x1b[H");
        }
        first = false;
        match art {
            Some(a) => eprint!("{a}"),
            None => out.warn("could not draw the QR here"),
        }
        if let Some(p) = path {
            out.hint(&format!("image: {}", p.display()));
        }
        out.info("Waiting for approval... (Ctrl+C to stop)");
    })?;
    let _ = std::fs::remove_file(std::env::temp_dir().join("pocketful-login-qr.png"));
    finish_login(app, &approved.token, &approved.client_id, "", None, read_only, true)
}

/// Check a token from a QR sign-in. Returns true when the server accepts it only without P-DeviceId: the web app
/// sends none, and the token the Pocketful app approves can be tied to that. Never marks the profile expired.
pub(crate) fn check_qr_token(app: &mut App, token: &str, client_id: &str) -> Result<bool> {
    app.api().set_session(Some(token.to_string()), Some(client_id.to_string()));
    // validateToken first (what the web app calls), with and without the device id; each retry waits a second,
    // because the web app checks a moment after the approval, not instantly. Then the profile endpoint, which
    // proves the token works for real calls even if validateToken disagrees.
    let attempts: [(&str, bool, u64); 5] =
        [("validateToken", true, 0), ("validateToken", false, 1), ("validateToken", true, 1), ("getProfile", true, 0), ("getProfile", false, 0)];
    let mut log = Vec::new();
    let mut first: Option<Error> = None;
    let mut accepted = None;
    for (what, with_device, wait) in attempts {
        std::thread::sleep(Duration::from_secs(wait));
        app.api().send_device.set(with_device);
        let r = if what == "validateToken" {
            app.api().get("v3/authapis/validateToken", Opts::default().q("token", token).q("userId", client_id))
        } else {
            app.api().post("v1/user/profile/getProfile", &json!({"clientId": client_id}))
        };
        match r {
            Ok(_) => {
                log.push(json!({"call": what, "deviceId": with_device, "ok": true}));
                accepted = Some(!with_device);
                break;
            }
            Err(e) => {
                let (status, code) = match &e {
                    Error::Api { status, code, .. } => (*status, code.clone()),
                    _ => (0, None),
                };
                log.push(json!({"call": what, "deviceId": with_device, "ok": false, "status": status, "code": code, "message": e.to_string()}));
                // Anything but a token rejection (network, 5xx) is not worth retrying.
                if !e.session_expired() {
                    app.api().expired.set(false);
                    app.api().send_device.set(true);
                    write_qr_report(token, client_id, &log);
                    return Err(e);
                }
                first.get_or_insert(e);
            }
        }
    }
    // A rejected QR token says nothing about the profile's saved session.
    app.api().expired.set(false);
    match accepted {
        Some(no_device) => {
            if log.len() > 1 {
                write_qr_report(token, client_id, &log);
            }
            Ok(no_device)
        }
        None => {
            app.api().send_device.set(true);
            let path = write_qr_report(token, client_id, &log);
            let first = first.map(|e| e.to_string()).unwrap_or_default();
            Err(Error::hinted(
                "QrRejected",
                format!("Pocketful did not accept the QR sign-in ({first})"),
                match path {
                    Some(p) => format!("use your password or an email code; details (no secrets) in {}", p.display()),
                    None => "use your password or an email code instead".into(),
                },
            ))
        }
    }
}

/// What a QR sign-in looked like, without any secret: frame field names, token shape and JWT claim names,
/// and each server answer. Written to `qr-debug.json` in the config folder for troubleshooting.
fn write_qr_report(token: &str, client_id: &str, attempts: &[Value]) -> Option<std::path::PathBuf> {
    let mut jwt = Value::Null;
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() == 3 {
        let names = |i: usize| -> Value {
            crate::qr::b64_decode(parts[i])
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .and_then(|v| v.as_object().cloned())
                .map(|o| {
                    let mut out = serde_json::Map::new();
                    for (k, v) in o {
                        // Times and the algorithm are safe to keep; everything else is reduced to its type.
                        let keep = matches!(k.as_str(), "exp" | "iat" | "nbf" | "alg" | "typ");
                        out.insert(k, if keep { v } else { json!(type_name(&v)) });
                    }
                    Value::Object(out)
                })
                .unwrap_or(Value::Null)
        };
        jwt = json!({"header": names(0), "claims": names(1)});
    }
    let report = json!({
        "version": crate::http::VERSION,
        "at": crate::util::now_ms() / 1000,
        "clientIdLength": client_id.len(),
        "frame": crate::qr::last_approval_shape(),
        "token": {"length": token.len(), "dots": token.matches('.').count(), "whitespace": token.chars().any(char::is_whitespace), "jwt": jwt},
        "attempts": attempts,
    });
    let path = config::config_dir().join("qr-debug.json");
    std::fs::create_dir_all(config::config_dir()).ok()?;
    std::fs::write(&path, serde_json::to_string_pretty(&report).ok()?).ok()?;
    Some(path)
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn finish_login(app: &mut App, token: &str, client_id: &str, name: &str, email: Option<String>, read_only: bool, validate: bool) -> Result<()> {
    let no_device = if validate { check_qr_token(app, token, client_id)? } else { false };
    app.api().set_session(Some(token.to_string()), Some(client_id.to_string()));
    app.api().send_device.set(!no_device);
    let mut name = name.to_string();
    let mut email = email;
    if (name.is_empty() || email.is_none())
        && let Ok(p) = app.api().post("v1/user/profile/getProfile", &json!({"clientId": client_id}))
    {
        let p = p.get("profile").cloned().unwrap_or(p);
        if name.is_empty() {
            name = s(p.get("name"));
        }
        if email.is_none() {
            email = Some(s(p.get("emailId"))).filter(|e| !e.is_empty());
        }
    }
    let profile = app.profile.clone();
    let first_profile = app.cfg.profiles.values().all(|p| p.client_id.is_none());
    let p = app.cfg.profile_mut(&profile);
    p.client_id = Some(client_id.to_string());
    p.name = Some(name.clone()).filter(|n| !n.is_empty());
    p.email = email;
    p.logged_in_at = Some(crate::util::ist_datetime(crate::util::now_ms()));
    p.expired = false;
    p.no_device_id = no_device;
    if read_only {
        p.read_only = true;
    }
    let store = config::write_token(&profile, p, token);
    if first_profile {
        app.cfg.current = profile.clone();
    }
    app.cfg.save()?;
    if app.g.json {
        app.out.json(&json!({"ok": true, "profile": profile, "clientId": client_id, "name": name, "tokenStore": store}));
    } else {
        let who = if name.is_empty() { client_id.to_string() } else { format!("{name} ({client_id})") };
        app.out.success(&format!("Signed in as {who} on profile '{profile}'"));
        app.out.hint(&format!("token saved in the {store}"));
    }
    Ok(())
}

pub fn logout(app: &mut App) -> Result<()> {
    if let Ok(_c) = app.session()
        && let Err(e) = app.api().delete_with("v2/user/logout", Some(&json!({})), Opts::default())
    {
        app.out.hint(&format!("server logout: {e}"));
    }
    let name = app.profile.clone();
    if let Some(p) = app.cfg.profiles.get_mut(&name) {
        config::clear_token(&name, p);
        p.expired = false;
    }
    app.cfg.save()?;
    if app.g.json {
        app.out.json(&json!({"ok": true, "profile": name}));
    } else {
        app.out.success(&format!("Signed out of profile '{name}'"));
    }
    Ok(())
}

pub fn whoami(app: &mut App) -> Result<()> {
    let c = app.session()?;
    let token = app.token().unwrap_or_default();
    app.api().get("v3/authapis/validateToken", Opts::default().q("token", &token).q("userId", &c))?;
    let prof = app.api().post("v1/user/profile/getProfile", &json!({"clientId": c})).unwrap_or(Value::Null);
    let p = prof.get("profile").cloned().unwrap_or(prof);
    let saved = app.cfg.profiles.get(&app.profile).cloned().unwrap_or_default();
    if app.g.json {
        app.out.json(&json!({"ok": true, "profile": app.profile, "clientId": c, "name": s(p.get("name")), "email": s(p.get("emailId")),
            "readOnly": app.read_only(), "loggedInAt": saved.logged_in_at, "details": p}));
        return Ok(());
    }
    app.out.kv(&[
        ("Client", c.clone()),
        ("Name", s(p.get("name"))),
        ("Email", s(p.get("emailId"))),
        ("Mobile", mask(&s(p.get("mobileNo")))),
        ("Profile", app.profile.clone()),
        ("Signed in", saved.logged_in_at.unwrap_or_default()),
        ("Mode", if app.read_only() { "read-only".into() } else { "trading".into() }),
        ("Session", app.out.c(Style::Green, "valid")),
    ]);
    Ok(())
}

pub fn profile(app: &mut App, cmd: ProfileCmd) -> Result<()> {
    match cmd {
        ProfileCmd::List => {
            if app.g.json {
                let list: Vec<Value> = app
                    .cfg
                    .profiles
                    .iter()
                    .map(|(n, p)| {
                        json!({"name": n, "current": *n == app.cfg.current, "clientId": p.client_id, "userName": p.name,
                        "signedIn": p.token.is_some() || p.token_store.is_some(), "expired": p.expired, "readOnly": p.read_only})
                    })
                    .collect();
                app.out.json(&list);
                return Ok(());
            }
            let mut t = crate::out::Table::new(vec![col(""), col("PROFILE").p(9), col("CLIENT"), col("NAME").max(24), col("STATUS"), col("MODE")])
                .empty("No profiles yet: run `pf login`.");
            for (n, p) in &app.cfg.profiles {
                let signed = p.token.is_some() || p.token_store.is_some();
                let status = if !signed {
                    crate::out::styled("signed out", Some(Style::Dim))
                } else if p.expired {
                    crate::out::styled("expired", Some(Style::Yellow))
                } else {
                    crate::out::styled("signed in", Some(Style::Green))
                };
                t.push(vec![
                    (if *n == app.cfg.current { "*" } else { "" }).into(),
                    n.as_str().into(),
                    p.client_id.clone().unwrap_or_default().into(),
                    p.name.clone().unwrap_or_default().into(),
                    status,
                    (if p.read_only { "read-only" } else { "" }).into(),
                ]);
            }
            app.out.table(&t);
        }
        ProfileCmd::Use { name } => {
            if !app.cfg.profiles.contains_key(&name) {
                return Err(Error::hinted("NotFound", format!("No profile '{name}'"), format!("pf login --profile {name}")));
            }
            app.cfg.current = name.clone();
            app.cfg.save()?;
            app.out.success(&format!("Default profile is now '{name}'"));
        }
        ProfileCmd::Set { name, read_only } => {
            let Some(p) = app.cfg.profiles.get_mut(&name) else { return Err(Error::not_found(format!("No profile '{name}'"))) };
            if let Some(r) = read_only {
                p.read_only = r;
            }
            app.cfg.save()?;
            app.out.success(&format!("Profile '{name}' updated"));
        }
        ProfileCmd::Remove { name } => {
            let Some(mut p) = app.cfg.profiles.remove(&name) else { return Err(Error::not_found(format!("No profile '{name}'"))) };
            config::clear_token(&name, &mut p);
            if app.cfg.current == name {
                app.cfg.current = app.cfg.profiles.keys().next().cloned().unwrap_or_else(|| "default".into());
            }
            app.cfg.save()?;
            app.out.success(&format!("Removed profile '{name}'"));
        }
    }
    Ok(())
}

pub fn config_cmd(app: &mut App, cmd: ConfigCmd) -> Result<()> {
    match cmd {
        ConfigCmd::Path => app.out.print(&config_path().display().to_string()),
        ConfigCmd::Show => {
            let st = &app.cfg.settings;
            if app.g.json {
                app.out.json(&json!({"path": config_path(), "currentProfile": app.cfg.current, "apiBase": app.api_base(), "feedHost": app.feed_host(),
                    "qrUrl": app.qr_url(), "confirmAbove": st.confirm_above}));
                return Ok(());
            }
            app.out.kv(&[
                ("config", config_path().display().to_string()),
                ("profile", app.cfg.current.clone()),
                ("api-base", app.api_base()),
                ("feed-host", app.feed_host()),
                ("qr-url", app.qr_url()),
                ("confirm-above", st.confirm_above.map(|v| format!("Rs {}", crate::out::money(v, 0))).unwrap_or_else(|| "off".into())),
            ]);
        }
        ConfigCmd::Set { key, value } => {
            let v = value.trim().to_string();
            let st = &mut app.cfg.settings;
            match key.as_str() {
                "api-base" => {
                    if !v.is_empty() && !v.starts_with("https://") {
                        return Err(Error::usage("api-base must be an https:// URL"));
                    }
                    st.api_base = Some(v).filter(|x| !x.is_empty());
                }
                "feed-host" => st.feed_host = Some(v).filter(|x| !x.is_empty()),
                "qr-url" => {
                    if !v.is_empty() && !v.starts_with("wss://") {
                        return Err(Error::usage("qr-url must be a wss:// URL"));
                    }
                    st.qr_url = Some(v).filter(|x| !x.is_empty());
                }
                "confirm-above" => {
                    st.confirm_above = if v.is_empty() || v == "off" {
                        None
                    } else {
                        Some(v.replace(',', "").parse::<f64>().map_err(|_| Error::usage("confirm-above takes a rupee amount or 'off'"))?)
                    }
                }
                k => return Err(Error::usage_hint(format!("Unknown setting '{k}'"), "api-base, feed-host, qr-url, confirm-above")),
            }
            app.cfg.save()?;
            app.out.success(&format!("{key} updated"));
        }
    }
    Ok(())
}

pub fn doctor(app: &mut App) -> Result<()> {
    let mut checks: Vec<(String, bool, String)> = vec![];
    let dir = config::config_dir();
    let writable = std::fs::create_dir_all(&dir).is_ok() && {
        let probe = dir.join(".probe");
        let ok = std::fs::write(&probe, b"x").is_ok();
        let _ = std::fs::remove_file(probe);
        ok
    };
    checks.push(("config dir".into(), writable, dir.display().to_string()));

    let t0 = Instant::now();
    let r = app.api().get("v1/info/session", Opts::default());
    checks.push((
        "api reachable".into(),
        r.is_ok(),
        match &r {
            Ok(_) => format!("{} in {} ms", app.api_base(), t0.elapsed().as_millis()),
            Err(e) => e.to_string(),
        },
    ));

    match app.session() {
        Ok(c) => {
            let token = app.token().unwrap_or_default();
            let v = app.api().get("v3/authapis/validateToken", Opts::default().q("token", &token).q("userId", &c));
            checks.push((
                "session".into(),
                v.is_ok(),
                match &v {
                    Ok(_) => format!("{c} on profile '{}'", app.profile),
                    Err(e) => e.to_string(),
                },
            ));
            if v.is_ok() {
                let t1 = Instant::now();
                let mut feed = crate::feed::Feed::new(&app.feed_host(), &c, &token, app.g.debug);
                let f = feed.connect();
                feed.close();
                checks.push((
                    "market feed".into(),
                    f.is_ok(),
                    match &f {
                        Ok(_) => format!("wss://{} in {} ms", app.feed_host(), t1.elapsed().as_millis()),
                        Err(e) => e.to_string(),
                    },
                ));
            }
        }
        Err(e) => checks.push(("session".into(), false, format!("{e} ({})", e.hint().unwrap_or_default()))),
    }
    let ok = checks.iter().all(|c| c.1);
    if app.g.json {
        app.out.json(&json!({"ok": ok, "version": crate::http::VERSION, "checks": checks.iter().map(|(n, o, d)| json!({"name": n, "ok": o, "detail": d})).collect::<Vec<_>>()}));
    } else {
        app.out.print(&format!("pf {}", crate::http::VERSION));
        for (n, o, d) in &checks {
            let mark = if *o { app.out.c(Style::Green, "✓") } else { app.out.c(Style::Red, "✗") };
            app.out.print(&format!("{mark} {n:<14} {d}"));
        }
    }
    if ok { Ok(()) } else { Err(Error::other("DoctorFailed", "Some checks failed")) }
}

fn replace_me(v: &mut Value, me: &str) {
    match v {
        Value::String(x) if x.contains("@me") => *x = x.replace("@me", me),
        Value::Array(a) => a.iter_mut().for_each(|x| replace_me(x, me)),
        Value::Object(o) => o.values_mut().for_each(|x| replace_me(x, me)),
        _ => {}
    }
}

pub fn api(app: &mut App, a: ApiArgs) -> Result<()> {
    let method = a.method.to_ascii_uppercase();
    if !matches!(method.as_str(), "GET" | "POST" | "PUT" | "DELETE") {
        return Err(Error::usage("Method must be GET, POST, PUT or DELETE"));
    }
    if a.path.contains("://") || a.path.starts_with("//") {
        return Err(Error::usage("Give a path relative to the API base (full URLs are refused so the token never leaves the gateway)"));
    }
    let me = app.session().ok();
    let mut query = vec![];
    for kv in &a.query {
        let (k, v) = kv.split_once('=').ok_or_else(|| Error::usage(format!("--query takes k=v ({kv})")))?;
        let v = if v == "@me" { me.clone().unwrap_or_default() } else { v.to_string() };
        query.push((k.to_string(), v));
    }
    let mut body = match a.body.as_deref() {
        None => None,
        Some("-") => {
            let mut t = String::new();
            std::io::stdin().read_to_string(&mut t)?;
            Some(serde_json::from_str::<Value>(&t)?)
        }
        Some(b) if b.starts_with('@') && b != "@me" => Some(serde_json::from_str::<Value>(&std::fs::read_to_string(&b[1..])?)?),
        Some(b) => Some(serde_json::from_str::<Value>(b).map_err(|e| Error::usage(format!("--body is not valid JSON: {e}")))?),
    };
    if let (Some(b), Some(m)) = (body.as_mut(), me.as_deref()) {
        replace_me(b, m);
    }
    let path = a.path.trim_start_matches('/').to_string();
    let read = method == "GET"
        || path.contains("fetch")
        || path.contains("pendingOrder")
        || path.contains("completedOrder")
        || path.contains("getPositions")
        || path.contains("scripInfo")
        || path.contains("lastTradedPrice")
        || path.contains("chartData")
        || path.contains("getProfile")
        || path.contains("marginCalculations")
        || path.contains("brokerCharges")
        || path.contains("optionchain");
    if !read {
        let plan =
            Plan { method: leak(&method), path: path.clone(), query: query.clone(), body: body.clone(), kind: "api".into(), warnings: vec![], slices: 1 };
        if !app.confirm(&format!("{method} {path}"), &[plan], None)? {
            return Ok(());
        }
    }
    let opts = Opts { query, raw: a.raw, ..Default::default() };
    let r = app.api().send(leak(&method), &path, body.as_ref(), &opts)?;
    app.out.json(&r);
    Ok(())
}

fn leak(m: &str) -> &'static str {
    match m {
        "GET" => "GET",
        "POST" => "POST",
        "PUT" => "PUT",
        _ => "DELETE",
    }
}

/// "9876543210" -> "******3210"
fn mask(v: &str) -> String {
    let n = v.chars().count();
    if n <= 4 {
        return v.to_string();
    }
    format!("{}{}", "*".repeat(n - 4), v.chars().skip(n - 4).collect::<String>())
}
