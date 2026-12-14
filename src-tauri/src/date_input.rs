use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToFileTime};

const DAY: u64 = 864_000_000_000;

pub fn local_seconds() -> u64 {
    let now = unsafe { GetLocalTime() };
    let mut file = FILETIME::default();
    let _ = unsafe { SystemTimeToFileTime(&now, &mut file) };
    ((u64::from(file.dwHighDateTime) << 32) | u64::from(file.dwLowDateTime)) / 10_000_000
}

pub fn today() -> u64 {
    local_seconds() / 86_400
}

pub fn from_parts(year: u16, month: u16, day: u16, hour: u16, minute: u16) -> Option<u64> {
    let date = SYSTEMTIME { wYear: year, wMonth: month, wDay: day, wHour: hour, wMinute: minute, ..SYSTEMTIME::default() };
    let mut file = FILETIME::default();
    unsafe { SystemTimeToFileTime(&date, &mut file) }.ok()?;
    Some(((u64::from(file.dwHighDateTime) << 32) | u64::from(file.dwLowDateTime)) / 10_000_000)
}

pub fn label(day: u64) -> String {
    let value = day.saturating_mul(DAY);
    let file = FILETIME { dwLowDateTime: value as u32, dwHighDateTime: (value >> 32) as u32 };
    let mut date = SYSTEMTIME::default();
    if unsafe { FileTimeToSystemTime(&file, &mut date) }.is_err() {
        return String::new();
    }
    format!("{:04}-{:02}-{:02}", date.wYear, date.wMonth, date.wDay)
}

pub fn todo_due(raw: &str, day: u64) -> (&str, Option<u64>) {
    let input = raw.trim();
    let Some((title, date)) = input.rsplit_once(char::is_whitespace) else {
        return (input, None);
    };
    let offset = match date.to_ascii_lowercase().as_str() {
        "today" => 0,
        "tomorrow" => 1,
        value => {
            let days = ["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"];
            let Some(index) = days.iter().position(|name| *name == value) else { return (input, None) };
            (index as u64 + 7 - day % 7) % 7
        }
    };
    (title.trim(), Some(day + offset))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn extracts_a_relative_due_day_without_changing_task_text() {
        assert_eq!(todo_due("pay rent friday", 70), ("pay rent", Some(74)));
        assert_eq!(todo_due("buy milk tomorrow", 76), ("buy milk", Some(77)));
        assert_eq!(todo_due("buy milk", 76), ("buy milk", None));
    }
}
