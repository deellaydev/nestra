// Ревью изменений пространства (`d` в экране): git diff прямо в nest, замечание к любой строке
// (`c`), все замечания одним сообщением уходят агенту (`s`) — как «Annotate AI Diff» в Orca.

use crate::util::NAME;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum K {
    File, // diff --git … / новый файл
    Hunk, // @@ -a,b +c,d @@
    Add,
    Del,
    Ctx,
    Meta, // index …, ---, +++, прочее
}

pub struct Line {
    pub text: String,
    pub kind: K,
    pub file: Option<String>, // к какому файлу относится строка
    pub num: Option<u32>,     // номер строки в новой версии (для добавленных и контекста)
}

pub struct Note {
    pub at: usize, // индекс строки диффа
    pub text: String,
}

pub struct Review {
    pub ws: String,
    pub lines: Vec<Line>,
    pub sel: usize,
    pub notes: Vec<Note>,
    pub input: Option<String>, // сейчас пишем замечание
}

fn git(dir: &str, args: &[&str]) -> Option<String> {
    let out = crate::iso::command(std::path::Path::new(dir), "git", &[]).arg("-C").arg(dir).args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Изменения рабочей копии относительно последнего коммита + новые (неотслеживаемые) файлы.
pub fn load(ws: &str, dir: &str) -> Result<Review, String> {
    git(dir, &["rev-parse", "--show-toplevel"]).ok_or(format!("{dir} — не git-репозиторий"))?;
    let has_head = git(dir, &["rev-parse", "--verify", "--quiet", "HEAD"]).is_some();
    let mut text = if has_head {
        git(dir, &["diff", "HEAD", "--no-color", "--no-ext-diff", "-U3"]).unwrap_or_default()
    } else {
        git(dir, &["diff", "--no-color", "--no-ext-diff", "-U3"]).unwrap_or_default()
    };
    // новые файлы git diff не показывает — добавляем их как «целиком добавленные»
    let untracked = git(dir, &["ls-files", "--others", "--exclude-standard"]).unwrap_or_default();
    for f in untracked.lines().filter(|f| !f.is_empty()).take(30) {
        if let Some(d) = crate::iso::command(std::path::Path::new(dir), "git", &[]).arg("-C").arg(dir)
            .args(["diff", "--no-color", "--no-index", "--", "/dev/null", f]).output().ok() {
            text.push_str(&String::from_utf8_lossy(&d.stdout));
        }
    }
    let lines = parse(&text);
    if lines.is_empty() {
        return Err("изменений нет — всё закоммичено".into());
    }
    Ok(Review { ws: ws.to_string(), lines, sel: 0, notes: vec![], input: None })
}

fn parse(text: &str) -> Vec<Line> {
    let mut out = Vec::new();
    let mut file: Option<String> = None;
    let mut num: u32 = 0;
    for raw in text.lines() {
        let (kind, n) = if raw.starts_with("diff --git ") {
            // «diff --git a/x b/x» → x (берём часть после « b/»)
            file = raw.rsplit_once(" b/").map(|(_, f)| f.to_string());
            (K::File, None)
        } else if raw.starts_with("@@") {
            // @@ -a,b +c,d @@ — новая версия начинается со строки c
            num = raw.split_whitespace().nth(2)
                .and_then(|s| s.trim_start_matches('+').split(',').next()?.parse().ok()).unwrap_or(1);
            (K::Hunk, None)
        } else if raw.starts_with("+++") || raw.starts_with("---") || raw.starts_with("index ")
            || raw.starts_with("new file") || raw.starts_with("deleted file") || raw.starts_with("similarity")
            || raw.starts_with("rename ") || raw.starts_with("old mode") || raw.starts_with("new mode") {
            (K::Meta, None)
        } else if let Some(_) = raw.strip_prefix('+') {
            num += 1;
            (K::Add, Some(num - 1))
        } else if raw.starts_with('-') {
            (K::Del, None)
        } else if raw.starts_with(' ') {
            num += 1;
            (K::Ctx, Some(num - 1))
        } else {
            (K::Meta, None)
        };
        if kind == K::Meta {
            continue; // служебные строки git не показываем — только файлы, блоки и сам код
        }
        out.push(Line { text: raw.to_string(), kind, file: file.clone(), num: n });
    }
    out
}

impl Review {
    /// Где можно оставить замечание: строка кода с файлом (для удалённых — без номера).
    pub fn can_note(&self) -> bool {
        self.lines.get(self.sel).map(|l| l.file.is_some() && matches!(l.kind, K::Add | K::Del | K::Ctx)).unwrap_or(false)
    }
    pub fn next_file(&mut self, forward: bool) {
        let n = self.lines.len();
        let mut i = self.sel;
        loop {
            i = if forward { if i + 1 >= n { return } i + 1 } else { if i == 0 { return } i - 1 };
            if self.lines[i].kind == K::File {
                self.sel = i;
                return;
            }
        }
    }
    /// Одно сообщение агенту (одной строкой: перевод строки в поле ввода агента = «отправить»).
    pub fn message(&self) -> String {
        let parts: Vec<String> = self.notes.iter().enumerate().map(|(i, n)| {
            let l = &self.lines[n.at];
            let file = l.file.clone().unwrap_or_default();
            let place = match l.num { Some(k) => format!("{file}:{k}"), None => format!("{file} (удалённая строка)") };
            let code: String = l.text.chars().skip(1).collect::<String>().trim().chars().take(80).collect();
            format!("({}) {place} `{code}` — {}", i + 1, n.text.trim())
        }).collect();
        format!("Ревью твоих изменений (из {NAME}), замечания: {} Исправь, пожалуйста, и коротко ответь по каждому пункту.",
            parts.join("; "))
    }
}
