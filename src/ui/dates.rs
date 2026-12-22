//! Datas e durações em português, sem depender do idioma do sistema.

use gtk::glib::DateTime;

const DAYS: [&str; 7] = ["seg.", "ter.", "qua.", "qui.", "sex.", "sáb.", "dom."];
const MONTHS: [&str; 12] = [
    "janeiro", "fevereiro", "março", "abril", "maio", "junho", "julho", "agosto", "setembro", "outubro",
    "novembro", "dezembro",
];

fn local(epoch: i64) -> Option<DateTime> {
    DateTime::from_unix_local(epoch).ok()
}

pub fn time_of(epoch: i64) -> String {
    local(epoch).map_or(String::new(), |d| format!("{:02}:{:02}", d.hour(), d.minute()))
}

pub fn full(epoch: i64) -> String {
    local(epoch).map_or(String::new(), |d| {
        let month = MONTHS[d.month() as usize - 1];
        format!("{} de {month} de {} às {}", d.day_of_month(), d.year(), time_of(epoch))
    })
}

pub fn day_of(epoch: i64) -> String {
    match (local(epoch), DateTime::now_local().ok()) {
        (Some(d), Some(now)) => day_label(&d, &now),
        _ => String::new(),
    }
}

fn day_label(d: &DateTime, now: &DateTime) -> String {
    if d.ymd() == now.ymd() {
        return "Hoje".into();
    }
    if now.add_days(-1).is_ok_and(|y| y.ymd() == d.ymd()) {
        return "Ontem".into();
    }
    let month: String = MONTHS[d.month() as usize - 1].chars().take(3).collect();
    let year = if d.year() == now.year() { String::new() } else { format!(" de {}", d.year()) };
    format!("{}, {} de {month}.{year}", DAYS[d.day_of_week() as usize - 1], d.day_of_month())
}

pub fn minutes(seconds: f64) -> String {
    format!("{} min", ((seconds / 60.0).round() as i64).max(1))
}

pub fn clock(seconds: f64) -> String {
    crate::summarize::clock((seconds * 1000.0) as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nomeia_os_dias() {
        let at = |y, m, d, h| DateTime::from_local(y, m, d, h, 0, 0.0).unwrap();
        let now = at(2027, 1, 1, 0);
        assert_eq!(day_label(&at(2027, 1, 1, 23), &now), "Hoje");
        assert_eq!(day_label(&at(2026, 12, 31, 1), &now), "Ontem");
        assert_eq!(day_label(&at(2026, 12, 21, 9), &now), "seg., 21 de dez. de 2026");
    }
}
