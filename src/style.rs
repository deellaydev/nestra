// Единый вид экранов nest (главный экран, профили, панели окна бота): палитра темы DelyOS
// (~/.config/nest/colors — рендерит themectl), значки и цвета статусов, роли текста, заголовки
// разделов, строки «слева — справа» с выравниванием по правому краю, перенос, строка подсказок.
// Цвета по имени в tui.rs / side.rs / nav.rs не пишем — только через эти функции.
// atlas.rs пока рисует сам (его ведёт другой воркер).
use crate::state::St;
use crate::util::Colors;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

/// Статус для показа: значок, слово, ключ цвета темы.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Mark {
    pub icon: &'static str,
    pub label: &'static str,
    pub color: &'static str,
}

const fn m(icon: &'static str, label: &'static str, color: &'static str) -> Mark {
    Mark { icon, label, color }
}

// Одни и те же везде: список nest, панели бота, дашборд/autodash (там — те же цвета: жёлтый работает,
// зелёный готово, красный — ждёт тебя).
pub const WAITING: Mark = m("●", "ждёт тебя", "red");
pub const WORKING: Mark = m("◐", "работает", "yellow");
pub const DONE: Mark = m("✓", "готово", "green");
pub const IDLE: Mark = m("○", "свободен", "muted");
pub const SLEEP: Mark = m("☾", "спит", "muted");
pub const CRASHED: Mark = m("✗", "упал", "red");
pub const CLOSED: Mark = m("■", "закрылся", "muted");
pub const START: Mark = m("…", "запуск", "muted");
pub const MESSAGE: Mark = m("✉", "сообщение", "magenta");
pub const QUIET: Mark = m("○", "тихо", "muted");
pub const SHELL: Mark = m("·", "оболочка", "muted");

pub fn of(st: St) -> Mark {
    match st {
        St::Waiting => WAITING,
        St::Working => WORKING,
        St::Done => DONE,
        St::Idle => IDLE,
    }
}

/// Черта выбранной строки (слева, accent).
pub const BAR: &str = "▌";

pub fn col(c: &Colors, k: &str) -> Color {
    let (r, g, b) = c.rgb(k);
    Color::Rgb(r, g, b)
}
pub fn fg(c: &Colors, k: &str) -> Style {
    Style::new().fg(col(c, k))
}
/// Второстепенное: задача, папка, время, подписи полей.
pub fn muted(c: &Colors) -> Style {
    fg(c, "muted")
}
/// Заголовок раздела / окна.
pub fn head(c: &Colors) -> Style {
    fg(c, "accent").add_modifier(Modifier::BOLD)
}
/// Фон выбранной строки.
pub fn sel(c: &Colors, on: bool) -> Style {
    if on { Style::new().bg(col(c, "surface")) } else { Style::new() }
}
/// Рамки окон.
pub fn border(c: &Colors) -> Style {
    fg(c, "surface")
}
/// Отметка слева: выбранная строка — черта accent, иначе пробел.
pub fn bar(c: &Colors, on: bool) -> Span<'static> {
    Span::styled(if on { BAR } else { " " }, sel(c, on).fg(col(c, "accent")))
}

pub fn width(spans: &[Span]) -> usize {
    spans.iter().map(|s| s.width()).sum()
}

/// Обрезать строку до n колонок с «…» (по символам, перевод строки — пробел).
pub fn cut(s: &str, n: usize) -> String {
    // переводы строк и табуляция — пробелом; свои пробелы (колонки) не трогаем
    let one: String = s.trim_end().replace(['\n', '\r', '\t'], " ");
    if Span::raw(one.as_str()).width() <= n {
        return one;
    }
    let mut out = String::new();
    let mut w = 0;
    for ch in one.chars() {
        let cw = Span::raw(ch.to_string()).width();
        if w + cw + 1 > n {
            break;
        }
        out.push(ch);
        w += cw;
    }
    if n > 0 { out.push('…'); }
    out
}

/// Строка «слева … справа»: правая часть прижата к краю (числа, время), левая обрезается с конца,
/// промежуток — фоном bg (у выбранной строки — на всю ширину).
pub fn spread(left: Vec<Span<'static>>, right: Vec<Span<'static>>, w: usize, bg: Style) -> Line<'static> {
    let rw = width(&right);
    let room = w.saturating_sub(rw + if rw > 0 { 1 } else { 0 });
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut used = 0;
    for s in left {
        let sw = s.width();
        if used + sw <= room {
            used += sw;
            out.push(s);
        } else {
            let t = cut(&s.content, room - used);
            used += Span::raw(t.as_str()).width();
            out.push(Span::styled(t, s.style));
            break;
        }
    }
    let gap = w.saturating_sub(used + rw);
    out.push(Span::styled(" ".repeat(gap), bg));
    if used + rw <= w {
        out.extend(right);
    }
    Line::from(out)
}

/// Заголовок раздела: « ВОРКЕРЫ ─────── ●1 ◐2 » — название прописными (accent, жирный), черта цвета
/// рамки, справа — числа (уже раскрашенные).
pub fn section(c: &Colors, title: &str, right: Vec<Span<'static>>, w: usize) -> Line<'static> {
    let t = format!(" {} ", title.to_uppercase());
    let rw = width(&right);
    let tw = Span::raw(t.as_str()).width();
    let rule = w.saturating_sub(tw + rw + if rw > 0 { 2 } else { 1 });
    let mut v = vec![Span::styled(t, head(c)), Span::styled("─".repeat(rule), border(c))];
    if rw > 0 {
        v.push(Span::raw(" "));
        v.extend(right);
    }
    v.push(Span::raw(" ")); // поле справа — как слева
    Line::from(v)
}

/// Сводка статусов: «●1 ◐2 ✓1» — только ненулевые, каждый своим цветом.
pub fn counts(c: &Colors, list: &[(Mark, usize)]) -> Vec<Span<'static>> {
    let mut v = Vec::new();
    for (mk, n) in list.iter().filter(|(_, n)| *n > 0) {
        if !v.is_empty() { v.push(Span::raw(" ")); }
        v.push(Span::styled(format!("{}{n}", mk.icon), fg(c, mk.color)));
    }
    v
}

/// Перенос по словам в w колонок (длинное слово режется).
pub fn wrap(text: &str, w: usize) -> Vec<String> {
    let w = w.max(4);
    let mut out = Vec::new();
    for para in text.lines() {
        let mut cur = String::new();
        for word in para.split_whitespace() {
            let mut word = word.to_string();
            loop {
                let cw = cur.chars().count();
                let ww = word.chars().count();
                if cw == 0 && ww > w {
                    out.push(word.chars().take(w).collect());
                    word = word.chars().skip(w).collect();
                    continue;
                }
                if cw > 0 && cw + 1 + ww > w {
                    out.push(std::mem::take(&mut cur));
                    continue;
                }
                if cw > 0 { cur.push(' '); }
                cur.push_str(&word);
                break;
            }
        }
        if !cur.is_empty() { out.push(cur); }
    }
    out
}

/// Подсказки клавиш одной строкой: «Enter открыть   n новое   …». Текст — пары через « · »,
/// в паре клавиша и описание разделены « — » или первым пробелом. Клавиша — accent, описание — muted.
/// Не влезает — пары убираются с конца, кроме последней (обычно «? все клавиши» / «Esc назад»).
/// status — сообщение слева (ошибка/итог), цветом fg.
pub fn hints(c: &Colors, status: &str, text: &str, w: usize) -> Line<'static> {
    let pairs: Vec<(String, String)> = text.split(" · ").map(|p| {
        let p = p.trim();
        match p.split_once(" — ").or_else(|| p.split_once(' ')) {
            Some((k, d)) => (k.trim().to_string(), d.trim().to_string()),
            None => (p.to_string(), String::new()),
        }
    }).collect();
    let mut lead: Vec<Span<'static>> = vec![Span::raw(" ")];
    if !status.is_empty() {
        lead.push(Span::styled(status.to_string(), Style::new().fg(col(c, "fg"))));
        lead.push(Span::styled("  │  ", border(c)));
    }
    let lead_w = width(&lead);
    let pair_w = |p: &(String, String)| p.0.chars().count() + if p.1.is_empty() { 0 } else { 1 + p.1.chars().count() };
    let mut keep: Vec<&(String, String)> = pairs.iter().collect();
    let total = |k: &[&(String, String)]| k.iter().map(|p| pair_w(p)).sum::<usize>() + 3 * k.len().saturating_sub(1);
    while keep.len() > 1 && lead_w + total(&keep) > w {
        keep.remove(keep.len() - 2);
    }
    let mut v = lead;
    for (i, (k, d)) in keep.into_iter().enumerate() {
        if i > 0 { v.push(Span::raw("   ")); }
        v.push(Span::styled(k.clone(), fg(c, "accent")));
        if !d.is_empty() {
            v.push(Span::styled(format!(" {d}"), muted(c)));
        }
    }
    // статус длинный — обрезается вместе со строкой
    let line = Line::from(v);
    if line.width() > w {
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        return Line::styled(cut(&text, w), muted(c));
    }
    line
}

/// Поле формы: подпись справа выровнена в lw колонок, активная — accent.
pub fn label(c: &Colors, text: &str, lw: usize, on: bool) -> Span<'static> {
    Span::styled(format!(" {text:>lw$}  "), if on { fg(c, "accent").add_modifier(Modifier::BOLD) } else { muted(c) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_words() {
        assert_eq!(wrap("один два три четыре", 9), vec!["один два", "три", "четыре"]);
        assert_eq!(wrap("абвгдеёжзий", 4), vec!["абвг", "деёж", "зий"]);
        assert!(wrap("", 10).is_empty());
    }

    #[test]
    fn spread_right_aligned() {
        let l = spread(vec![Span::raw("имя")], vec![Span::raw("2м")], 10, Style::new());
        let s: String = l.spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(s, "имя     2м");
        let l = spread(vec![Span::raw("очень-длинное-имя")], vec![Span::raw("2м")], 10, Style::new());
        let s: String = l.spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(s, "очень-… 2м");
        assert_eq!(l.width(), 10);
    }

    #[test]
    fn hints_drop_from_end() {
        let c = Colors::load();
        let t = "Enter открыть · n новое · b бот · ? все клавиши";
        let s: String = hints(&c, "", t, 200).spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(s, " Enter открыть   n новое   b бот   ? все клавиши");
        let s: String = hints(&c, "", t, 34).spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(s, " Enter открыть   ? все клавиши");
        let s: String = hints(&c, "", "y / Enter — удалить · другая — отмена", 80).spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(s, " y / Enter удалить   другая отмена");
    }

    #[test]
    fn section_fits() {
        let c = Colors::load();
        let l = section(&c, "воркеры", vec![Span::raw("●1")], 30);
        assert_eq!(l.width(), 30);
        assert!(l.spans[0].content.contains("ВОРКЕРЫ"));
    }
}
