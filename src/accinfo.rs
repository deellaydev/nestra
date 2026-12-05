// Что известно об аккаунте локально: почта, тариф, состояние входа, лимиты. Только чтение файлов
// в папке аккаунта, без сети. Токены и прочие секреты НИКОГДА не выводятся и не пишутся в лог:
// из них берём лишь срок действия (поле exp внутри JWT Codex) и факт наличия refresh-токена.
//   Claude: <папка>/.claude.json → oauthAccount.emailAddress (стандартный — ~/.claude.json);
//           <папка>/.credentials.json → claudeAiOauth {expiresAt (мс), refreshToken?, refreshTokenExpiresAt,
//           subscriptionType}. Когда обновлялся — только время изменения файла (своего поля нет).
//   Codex:  <папка>/auth.json → tokens.id_token (JWT: email, https://api.openai.com/auth.chatgpt_plan_type),
//           tokens.access_token (JWT: exp), tokens.refresh_token?, last_refresh (RFC 3339).
//   Токен setup-token (вход на второй машине): <папка Claude>/.nest-oauth-token — кладёт `nest account token`,
//           читает claude-auth при запуске; здесь — только есть ли файл и когда записан (сам токен не читаем).
use crate::profile::Account;
use serde_json::Value;
use std::fs;

#[derive(Clone, Debug, Default)]
pub struct Info {
    pub email: Option<String>,
    pub plan: Option<String>,
    pub logged: bool,             // файл входа есть и в нём есть токен
    pub expires: Option<u64>,     // когда истекает токен доступа (epoch)
    pub refresh: bool,            // есть refresh-токен — агент обновит доступ сам
    pub refresh_until: Option<u64>, // до когда действует refresh (Claude хранит это поле)
    pub refreshed: Option<u64>,   // когда вход обновлялся (Codex last_refresh)
    pub written: Option<u64>,     // когда файл входа последний раз записан (Claude — другого нет)
    pub token: Option<u64>,       // есть токен setup-token (CLAUDE_CODE_OAUTH_TOKEN): когда записан файл (0 — неизвестно)
    pub limits: Vec<crate::limits::Seen>,
}

fn read(p: &std::path::Path) -> Option<Value> {
    serde_json::from_str(&crate::iso::read_text(p, 64 << 20)?).ok() // файлы аккаунта агента — от его имени
}

fn mtime(p: &std::path::Path) -> Option<u64> {
    fs::metadata(p).ok()?.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_secs())
}

/// Полезная часть JWT (вторая, base64url) — только разобрать, сам токен никуда не идёт.
fn jwt_claims(token: &str) -> Option<Value> {
    let part = token.split('.').nth(1)?;
    serde_json::from_slice(&b64url(part)?).ok()
}

fn b64url(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        } as u32)
    };
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for &c in s.as_bytes().iter().filter(|&&c| c != b'=') {
        acc = (acc << 6) | val(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// «2026-12-03T22:50:14.48Z» → epoch (только UTC «Z» и ±ЧЧ:ММ).
pub fn rfc3339(s: &str) -> Option<u64> {
    let (date, rest) = s.split_once('T')?;
    let d: Vec<i64> = date.split('-').map(|x| x.parse().ok()).collect::<Option<_>>()?;
    let (time, off) = match rest.find(['Z', '+', '-']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "Z"),
    };
    let t: Vec<f64> = time.split(':').map(|x| x.parse().ok()).collect::<Option<_>>()?;
    if d.len() != 3 || t.len() != 3 { return None; }
    let (y, m, dd) = (d[0] - (d[1] <= 2) as i64, d[1], d[2]);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + dd - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let mut secs = days * 86400 + (t[0] * 3600.0 + t[1] * 60.0 + t[2]) as i64;
    if off != "Z" && off.len() >= 6 {
        let sign = if off.starts_with('-') { -1 } else { 1 };
        let h: i64 = off[1..3].parse().ok()?;
        let mm: i64 = off[4..6].parse().ok()?;
        secs -= sign * (h * 3600 + mm * 60);
    }
    u64::try_from(secs).ok()
}

/// Файл токена setup-token в папке аккаунта Claude (рядом с .credentials.json; имя с «token» — sync его не берёт).
pub const TOKEN_FILE: &str = ".nest-oauth-token";

/// Когда записан файл токена (только stat): в доме агента владельцу не войти в папку — stat от имени агента.
fn token_time(p: &std::path::Path) -> Option<u64> {
    if let Some(t) = mtime(p) { return Some(t); }
    if !crate::iso::under_agent(p) { return None; }
    let o = crate::iso::sh(p, "[ -f \"$1\" ] && exec stat -c %Y -- \"$1\"", &[p], None).ok()?;
    Some(String::from_utf8_lossy(&o).trim().parse().unwrap_or(0))
}

pub fn get(acc: &Account) -> Info {
    let mut i = Info { limits: crate::limits::of(&acc.name), ..Default::default() };
    let dir = acc.config_dir();
    if acc.agent == "codex" {
        let p = dir.join("auth.json");
        i.written = mtime(&p);
        // файл входа агента (600, его) владельцу не прочитать — есть файл, значит вход есть
        let Some(v) = read(&p) else { i.logged = i.written.is_some() && crate::iso::under_agent(&p); return i };
        let t = &v["tokens"];
        if let Some(c) = t["id_token"].as_str().and_then(jwt_claims) {
            i.email = c["email"].as_str().map(str::to_string);
            i.plan = c.pointer("/https:~1~1api.openai.com~1auth/chatgpt_plan_type").and_then(Value::as_str).map(str::to_string);
        }
        i.expires = t["access_token"].as_str().and_then(jwt_claims).and_then(|c| c["exp"].as_u64());
        i.refresh = t["refresh_token"].as_str().map(|s| !s.is_empty()).unwrap_or(false);
        i.refreshed = v["last_refresh"].as_str().and_then(rfc3339);
        // вход по API-ключу (без ChatGPT) — тоже вход
        i.logged = t["access_token"].as_str().map(|s| !s.is_empty()).unwrap_or(false)
            || v["OPENAI_API_KEY"].as_str().map(|s| !s.is_empty()).unwrap_or(false);
        if i.plan.is_none() && v["OPENAI_API_KEY"].as_str().map(|s| !s.is_empty()).unwrap_or(false) {
            i.plan = Some("API-ключ".into());
        }
    } else {
        if let Some(v) = read(&acc.claude_json()) {
            i.email = v.pointer("/oauthAccount/emailAddress").and_then(Value::as_str).map(str::to_string);
            i.plan = v.pointer("/oauthAccount/organizationType").and_then(Value::as_str).map(str::to_string);
        }
        let p = dir.join(".credentials.json");
        i.written = mtime(&p);
        let cred = read(&p); // в доме агента — от его имени (sudo): один раз
        if cred.is_none() { i.logged = i.written.is_some() && crate::iso::under_agent(&p); }
        if let Some(v) = cred {
            let o = &v["claudeAiOauth"];
            i.logged = o["accessToken"].as_str().map(|s| !s.is_empty()).unwrap_or(false);
            i.expires = o["expiresAt"].as_u64().map(|ms| ms / 1000);
            i.refresh = o["refreshToken"].as_str().map(|s| !s.is_empty()).unwrap_or(false);
            i.refresh_until = o["refreshTokenExpiresAt"].as_u64().map(|ms| ms / 1000);
            if let Some(s) = o["subscriptionType"].as_str() { i.plan = Some(s.to_string()); }
        }
        // токен setup-token важнее /login (приоритет CLAUDE_CODE_OAUTH_TOKEN выше): вход есть, что бы ни было в .credentials
        i.token = token_time(&dir.join(TOKEN_FILE));
        if i.token.is_some() { i.logged = true; }
    }
    i
}

/// Срок токен не сообщает — только «на год с <дата файла>».
fn token_since(t: u64) -> String {
    if t == 0 { " (на год с записи файла)".into() } else { format!(" · на год с {}", crate::util::stamp(t)) }
}

impl Info {
    /// Вход одной строкой, честно — только то, что лежит в файлах.
    pub fn login_text(&self) -> (String, bool) {
        use crate::util::{stamp, now};
        if !self.logged {
            return ("вход не выполнен".into(), false);
        }
        if let Some(t) = self.token { return (format!("вход: токен setup-token{}", token_since(t)), true); }
        let mut s = String::from("вход есть");
        let mut ok = true;
        match self.expires {
            Some(e) if e > now() => s.push_str(&format!(" · токен до {}", stamp(e))),
            Some(e) if self.refresh => s.push_str(&format!(" · токен истёк {} — обновится сам", stamp(e))),
            Some(e) => { s.push_str(&format!(" · токен истёк {} — нужно войти заново", stamp(e))); ok = false; }
            None => s.push_str(" · срок токена в файлах не указан"),
        }
        if self.refresh {
            match self.refresh_until {
                Some(r) if r <= now() => { s.push_str(&format!(" · refresh истёк {} — нужно войти заново", stamp(r))); ok = false; }
                Some(r) => s.push_str(&format!(" · refresh до {}", stamp(r))),
                None => s.push_str(" · есть refresh"),
            }
        }
        match (self.refreshed, self.written) {
            (Some(r), _) => s.push_str(&format!(" · обновлён {}", stamp(r))),
            (None, Some(w)) => s.push_str(&format!(" · файл входа записан {}", stamp(w))),
            _ => {}
        }
        (s, ok)
    }

    /// Лимиты одной строкой: «5 часов 34% (сброс 15:30) · неделя 12% (сброс 09.12 10:00) · данные 5м назад».
    pub fn limits_text(&self) -> Option<String> {
        use crate::util::{age, stamp};
        if self.limits.is_empty() { return None; }
        let mut parts: Vec<String> = self.limits.iter().map(|w| {
            if w.resets != 0 && w.resets <= crate::util::now() { format!("{} — сброшен {}", w.name, stamp(w.resets)) }
            else { format!("{} {:.0}% (сброс {})", w.name, w.used, stamp(w.resets)) }
        }).collect();
        let upd = self.limits.iter().map(|w| w.updated).max().unwrap_or(0);
        if upd > 0 { parts.push(format!("данные {} назад", age(upd))); }
        Some(parts.join(" · "))
    }

    /// Коротко для дашборда: («вход до 08:20» | «нет входа» | …, уровень ok/warn/none).
    pub fn login_short(&self) -> (String, &'static str) {
        use crate::util::{now, stamp};
        if !self.logged { return ("нет входа".into(), "none"); }
        if self.token.is_some() { return ("вход · токен setup-token".into(), "ok"); }
        if self.refresh_until.map(|r| r <= now()).unwrap_or(false) { return ("вход истёк".into(), "warn"); }
        match self.expires {
            Some(e) if e > now() => (format!("вход · токен до {}", stamp(e)), "ok"),
            Some(_) if self.refresh => ("вход · обновится сам".into(), "ok"),
            Some(_) => ("токен истёк".into(), "warn"),
            None => ("вход есть".into(), "ok"),
        }
    }

    pub fn who(&self) -> String {
        match (&self.email, &self.plan) {
            (Some(e), Some(p)) => format!("{e} · {p}"),
            (Some(e), None) => e.clone(),
            (None, Some(p)) => format!("почта неизвестна · {p}"),
            (None, None) => "почта неизвестна".into(),
        }
    }
}
