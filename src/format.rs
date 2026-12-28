/// Formatting utilities for sizes, counts, durations, percentages, and CSV/JSON escaping.

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    const TB: f64 = GB * 1024.0;

    if bytes < 1024 {
        return format!("{} B", bytes);
    }
    let b = bytes as f64;
    if b < MB {
        let v = b / KB;
        if v >= 100.0 {
            format!("{:.0} KB", v)
        } else {
            format!("{:.1} KB", v)
        }
    } else if b < GB {
        let v = b / MB;
        if v >= 100.0 {
            format!("{:.1} MB", v)
        } else {
            format!("{:.2} MB", v)
        }
    } else if b < TB {
        let v = b / GB;
        if v >= 100.0 {
            format!("{:.1} GB", v)
        } else {
            format!("{:.2} GB", v)
        }
    } else {
        format!("{:.2} TB", b / TB)
    }
}

pub fn format_bytes_compact(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    const TB: f64 = GB * 1024.0;

    if bytes < 1024 {
        return format!("{}B", bytes);
    }
    let b = bytes as f64;
    if b < MB {
        format!("{:.0}KB", b / KB)
    } else if b < GB {
        format!("{:.1}MB", b / MB)
    } else if b < TB {
        format!("{:.1}GB", b / GB)
    } else {
        format!("{:.2}TB", b / TB)
    }
}

pub fn format_count(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let len = bytes.len();
    if len <= 3 {
        return s;
    }
    let mut out = String::with_capacity(len + len / 3);
    for (i, &ch) in bytes.iter().enumerate() {
        if i > 0 && (len - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch as char);
    }
    out
}

pub fn format_percent(part: u64, total: u64) -> String {
    if total == 0 || part == 0 {
        return String::from("0.0%");
    }
    let pct = (part as f64 / total as f64) * 100.0;
    if pct >= 99.95 {
        String::from("100%")
    } else if pct < 0.1 {
        String::from("<0.1%")
    } else {
        format!("{:.1}%", pct)
    }
}

pub fn format_duration_ms(ms: u64) -> String {
    if ms < 1000 {
        format!("{} ms", ms)
    } else if ms < 60_000 {
        format!("{:.2} s", ms as f64 / 1000.0)
    } else {
        let secs = ms / 1000;
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

pub fn csv_escape(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') || s.contains('\r') {
        let mut out = String::with_capacity(s.len() + 4);
        out.push('"');
        for ch in s.chars() {
            if ch == '"' {
                out.push('"');
            }
            out.push(ch);
        }
        out.push('"');
        out
    } else {
        s.to_string()
    }
}

pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
