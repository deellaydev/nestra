// Расписание задач для nestd: подмножество OnCalendar systemd — ровно то, что пишет bots::calendar
// («Mon..Fri *-*-* 09:00», «*-*-* 21:00», «hourly», …). Время местное (jiff: пояс и переход на летнее время),
// так что systemd-analyze не нужен.
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::Timestamp;

#[derive(Clone, Debug, PartialEq)]
pub struct Spec(When);

#[derive(Clone, Debug, PartialEq)]
enum When {
    /// каждые n секунд по местным часам (60 — каждую минуту, 3600 — каждый час)
    Round(i64),
    /// дни недели (бит 0 — понедельник) и время суток
    At { days: u8, h: i8, m: i8, s: i8 },
}

const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// minutely | hourly | daily | weekly | [ДНИ ][*-*-* ]ЧЧ:ММ[:СС], ДНИ — «Mon,Wed..Fri».
pub fn parse(s: &str) -> Result<Spec, String> {
    parse_(s).map(Spec).ok_or_else(|| format!(
        "не понимаю расписание «{}»: можно «будни 09:00», «ежедневно 21:00», «каждый час»", s.escape_debug()))
}

fn parse_(s: &str) -> Option<When> {
    let all = 0x7f;
    match s {
        "minutely" => return Some(When::Round(60)),
        "hourly" => return Some(When::Round(3600)),
        "daily" => return Some(When::At { days: all, h: 0, m: 0, s: 0 }),
        "weekly" => return Some(When::At { days: 1, h: 0, m: 0, s: 0 }),
        _ => {}
    }
    let mut t: Vec<&str> = s.split(' ').collect();
    let time = t.pop()?;
    if t.last() == Some(&"*-*-*") { t.pop(); }
    let days = match t[..] {
        [] => all,
        [d] => days(d)?,
        _ => return None,
    };
    let n: Vec<i8> = time.split(':').map(|x| (1..=2).contains(&x.len()).then(|| x.parse().ok()).flatten())
        .collect::<Option<_>>()?;
    let (h, m, s) = match n[..] { [h, m] => (h, m, 0), [h, m, s] => (h, m, s), _ => return None };
    ((0..24).contains(&h) && (0..60).contains(&m) && (0..60).contains(&s)).then_some(When::At { days, h, m, s })
}

fn days(s: &str) -> Option<u8> {
    let day = |d: &str| DAYS.iter().position(|x| *x == d);
    let mut mask = 0u8;
    for part in s.split(',') {
        let (a, b) = match part.split_once("..") { Some((a, b)) => (day(a)?, day(b)?), None => (day(part)?, day(part)?) };
        if a > b { return None; }
        for i in a..=b { mask |= 1 << i; }
    }
    Some(mask)
}

/// Последний срок ≤ now.
pub fn prev(spec: &Spec, now: Timestamp, tz: &TimeZone) -> Option<Timestamp> {
    match spec.0 {
        When::Round(p) => Timestamp::from_second(floor(now, p, tz)).ok(),
        // назад до 8 суток: сегодня тоже, если срок уже прошёл
        When::At { .. } => (-1..=8).map(|i| on_day(spec, tz.to_datetime(now).date(), -i, tz))
            .find(|t| t.is_some_and(|t| t <= now)).flatten(),
    }
}

/// Первый срок > now.
pub fn next(spec: &Spec, now: Timestamp, tz: &TimeZone) -> Option<Timestamp> {
    match spec.0 {
        When::Round(p) => Timestamp::from_second(floor(now, p, tz) + p).ok(),
        When::At { .. } => (-1..=8).map(|i| on_day(spec, tz.to_datetime(now).date(), i, tz))
            .find(|t| t.is_some_and(|t| t > now)).flatten(),
    }
}

/// Начало текущего периода p секунд по местным часам (пояс с получасом — :30 по UTC).
fn floor(now: Timestamp, p: i64, tz: &TimeZone) -> i64 {
    let off = tz.to_offset(now).seconds() as i64;
    (now.as_second() + off).div_euclid(p) * p - off
}

/// Срок в день date+i (None — день не подходит). Время, которого в этот день нет (переход на летнее), — как
/// у systemd, сдвигается вперёд; повторённое (на зимнее) — первое: срок в сутки всегда один.
fn on_day(spec: &Spec, date: Date, i: i64, tz: &TimeZone) -> Option<Timestamp> {
    let When::At { days, h, m, s } = spec.0 else { return None };
    let d = date.checked_add(jiff::Span::new().days(i)).ok()?;
    if days & (1 << d.weekday().to_monday_zero_offset()) == 0 { return None; }
    tz.to_ambiguous_timestamp(d.at(h, m, s, 0)).compatible().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;

    fn tz() -> TimeZone { TimeZone::get("Europe/Berlin").unwrap() }
    fn at(y: i16, mo: i8, d: i8, h: i8, mi: i8) -> Timestamp {
        tz().to_ambiguous_timestamp(date(y, mo, d).at(h, mi, 0, 0)).compatible().unwrap()
    }
    fn p(s: &str) -> Spec { parse(s).unwrap_or_else(|e| panic!("{s}: {e}")) }

    #[test]
    fn parses_bot_calendar() {
        // что bots::calendar делает из «будни 09:00», «ежедневно 21:00», «каждый час», «выходные 10:00», «пн 10:00»
        // (сам calendar здесь не зовём: в режиме systemd он спрашивает systemd-analyze)
        for s in ["Mon..Fri *-*-* 09:00", "*-*-* 21:00", "hourly", "Sat,Sun *-*-* 10:00", "Mon *-*-* 10:00",
                  "minutely", "daily", "weekly", "09:00:30", "Mon,Wed..Fri 7:05"] {
            p(s);
        }
        assert_eq!(p("daily"), p("*-*-* 00:00"));
        assert_eq!(p("weekly"), p("Mon *-*-* 00:00:00"));
    }

    #[test]
    fn rejects() {
        for s in ["", "Mon..Fri 25:00", "*-*-1 09:00", "каждые 5 минут", "09:00\nExecStart=x", "Fri..Mon 09:00",
                  "Mon", "09:60", "Mon Tue 09:00", "09:00 Mon"] {
            let e = parse(s).expect_err(s);
            assert!(e.starts_with("не понимаю расписание «") && e.contains("«каждый час»"), "{e}");
        }
    }

    #[test]
    fn next_weekdays() {
        // 2027-03-05 — пятница
        assert_eq!(next(&p("Mon..Fri *-*-* 09:00"), at(2027, 3, 5, 10, 0), &tz()), Some(at(2027, 3, 8, 9, 0)));
        assert_eq!(next(&p("Mon..Fri *-*-* 09:00"), at(2027, 3, 5, 8, 0), &tz()), Some(at(2027, 3, 5, 9, 0)));
        assert_eq!(prev(&p("Mon..Fri *-*-* 09:00"), at(2027, 3, 8, 8, 0), &tz()), Some(at(2027, 3, 5, 9, 0)));
    }

    #[test]
    fn prev_daily() {
        let s = p("*-*-* 21:00");
        assert_eq!(prev(&s, at(2027, 3, 5, 20, 59), &tz()), Some(at(2027, 3, 4, 21, 0)));
        assert_eq!(prev(&s, at(2027, 3, 5, 21, 0), &tz()), Some(at(2027, 3, 5, 21, 0)));
        assert_eq!(next(&s, at(2027, 3, 5, 21, 0), &tz()), Some(at(2027, 3, 6, 21, 0)));
    }

    #[test]
    fn hourly() {
        let s = p("hourly");
        let now = at(2027, 3, 5, 10, 15);
        assert_eq!(prev(&s, now, &tz()), Some(at(2027, 3, 5, 10, 0)));
        assert_eq!(next(&s, now, &tz()), Some(at(2027, 3, 5, 11, 0)));
        // пояс с получасом: «каждый час» — по местным часам, а не по UTC
        let ind = TimeZone::get("Asia/Kolkata").unwrap();
        let t = ind.to_ambiguous_timestamp(date(2027, 3, 5).at(10, 15, 0, 0)).compatible().unwrap();
        assert_eq!(ind.to_datetime(next(&s, t, &ind).unwrap()), date(2027, 3, 5).at(11, 0, 0, 0));
        assert_eq!(next(&p("minutely"), now, &tz()), Some(at(2027, 3, 5, 10, 16)));
    }

    #[test]
    fn dst_once() {
        // 2027-03-28 в Берлине 02:00→03:00 (02:30 нет), 2027-10-31 03:00→02:00 (02:30 дважды)
        let s = p("*-*-* 02:30");
        for d in [date(2027, 3, 28), date(2027, 10, 31)] {
            let start = tz().to_ambiguous_timestamp(d.at(0, 0, 0, 0)).compatible().unwrap();
            let end = tz().to_ambiguous_timestamp(d.tomorrow().unwrap().at(0, 0, 0, 0)).compatible().unwrap();
            let (mut t, mut hits) = (start, 0);
            while let Some(n) = next(&s, t, &tz()).filter(|n| *n < end) { hits += 1; t = n; }
            assert_eq!(hits, 1, "{d}");
        }
    }
}
