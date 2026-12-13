//! Lightweight local one-time verification code (OTP) extraction (MS-507).
//!
//! Runs in sub-millisecond time over a message's subject and plain-text body/snippet with zero
//! external or AI dependencies, filtering common false positives (years, dates, currency amounts,
//! postal codes, order/tracking numbers, phone numbers, URLs, and CSS hex colors).
use std::sync::LazyLock;

use regex::Regex;

static URL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)https?://[^\s<>")'\]）】]+"#).expect("valid URL regex"));
static EMAIL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[A-Za-z0-9._%+\-]+@[A-Za-z0-9.\-]+\.[A-Za-z]{2,}").expect("valid email regex")
});
static HTML_TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<[^>]{1,200}>").expect("valid HTML tag regex"));

/// Strong OTP context keywords (English + Chinese).
static CONTEXT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)(?:",
        r"\b(?:verification\s+code|verify\s+code|security\s+code|login\s+code|sign[- ]?in\s+code|",
        r"auth(?:entication)?\s+code|confirmation?\s+code|access\s+code|activation\s+code|",
        r"recovery\s+code|secret\s+code|temporary\s+code|one[- ]?time\s+(?:code|passcode|password|pin)|",
        r"passcode|pin\s+code|verification\s+pin|otp|2fa|mfa|two[- ]?factor|",
        r"your\s+(?:[a-z0-9]+\s+){0,2}(?:verification|security|login|sign[- ]?in|one[- ]?time|auth(?:entication)?|confirmation?)?\s*code|",
        r"(?:use|enter)\s+(?:the\s+|this\s+)?(?:verification\s+|security\s+|login\s+|one[- ]?time\s+)?code|",
        r"verify\s+your\s+(?:email|account|device|identity|login|sign[- ]?in)|",
        r"confirm\s+your\s+(?:email|account|identity|login))\b",
        r"|",
        r"验证码|校验码|动态码|安全码|认证码|登录码|确认码|授权码|一次性密码|动态密码|临时密码|验证代码|短信验证|邮箱验证|身份验证|口令",
        r")",
    ))
    .expect("valid OTP context regex")
});

/// Priority 1a: Keyword immediately followed by code (English).
static DIRECT_EN_AFTER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)(?:\b(?:verification|verify|security|login|sign[- ]?in|auth(?:entication)?|",
        r"confirmation?|access|activation|one[- ]?time|otp|2fa|mfa|passcode|pin|secret|temporary)",
        r"(?:\s+(?:code|pin|passcode|password))?|",
        r"\b(?:your\s+(?:[a-z0-9]+\s+){0,2}code|(?:use|enter)\s+(?:the\s+|this\s+)?code|code))",
        r"\s*(?:is\b|:|=|—|–|-|\s){1,4}\s*",
        r"(?:[【\[\(「『]\s*)?",
        r"(?:G-)?([0-9]{3}[- ][0-9]{3}|[0-9]{4,8}|[A-Z0-9]{4,8})",
    ))
    .expect("valid English direct-after OTP regex")
});

/// Priority 1b: Keyword immediately followed by code (Chinese).
static DIRECT_ZH_AFTER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:验证码|校验码|动态码|安全码|认证码|登录码|确认码|授权码|一次性密码|动态密码|临时密码|验证代码|口令)",
        r"\s*(?:为|是|:|：|=|【|\[|\(|（|「|『|\s){0,4}",
        r"(?:G-)?([0-9]{3}[- ][0-9]{3}|[0-9]{4,8}|[A-Z0-9]{4,8})",
    ))
    .expect("valid Chinese direct-after OTP regex")
});

/// Priority 1c: Code immediately followed by keyword ("482910 is your GitHub verification code",
/// "G-739201 is your Google verification code", "482910 是您的验证码", "482910（登录验证码）").
static DIRECT_BEFORE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:G-)?([0-9]{3}[- ][0-9]{3}|[0-9]{4,8}|[A-Z0-9]{4,8})",
        r"(?:",
        r"\s+(?i:is\s+your\s+(?:[a-z0-9\-]+\s+){0,3}(?:verification|security|login|sign[- ]?in|auth(?:entication)?|confirmation?|one[- ]?time|otp|2fa|mfa)?\s*(?:code|passcode|pin|password|otp))\b",
        r"|",
        r"\s*(?i:[-–—]\s*(?:verification|security|login|sign[- ]?in|one[- ]?time)\s+code)\b",
        r"|",
        r"\s*(?:是|为)(?:您的|你的|本次|此次)?(?:登录|注册|安全|邮箱|短信|身份|二次)?(?:验证码|校验码|动态码|安全码|认证码|一次性密码|动态密码)",
        r"|",
        r"\s*[（(【\[]\s*(?:登录|注册|安全|邮箱|短信)?(?:验证码|校验码|动态码|安全码|认证码)\s*[）)】\]]",
        r")",
    ))
    .expect("valid direct-before OTP regex")
});

/// Priority 2: General candidate scanner used when strong OTP context exists in the text.
static CANDIDATE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:G-)?([0-9]{3}[- ][0-9]{3}|[0-9]{4,8}|[A-Z0-9]{6,8})").expect("valid OTP candidate regex")
});

/// Negative context keywords immediately preceding a non-OTP number (currency, order, date,
/// postal code, phone, hex color, issue/PR/commit, etc.).
static ANTI_PREFIX_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)(?:",
        r"[$¥￥€£]|",
        r"\b(?:usd|cny|rmb|eur|gbp|hkd|jpy|total|subtotal|amount|price|balance|paid|payment|",
        r"invoice|receipt|order|tracking|shipment|parcel|ticket|case|issue|pr|commit|sha|",
        r"zip|postal|po\s+box|tel|phone|fax|ext|call|color|background|copyright|since|",
        r"jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)\b|",
        r"©|",
        r"订单号?|运单号?|快递单?号?|物流单?号?|单号|工单|邮编|邮政编码|电话|手机|热线|客服|",
        r"金额|总计|合计|实付|应付|支付|付款|余额|价格|费用|账单|发票|版权|",
        r"\b(?:AL|AK|AZ|AR|CA|CO|CT|DE|FL|GA|HI|ID|IL|IN|IA|KS|KY|LA|ME|MD|MA|MI|MN|MS|MO|",
        r"MT|NE|NV|NH|NJ|NM|NY|NC|ND|OH|OK|OR|PA|RI|SC|SD|TN|TX|UT|VT|VA|WA|WV|WI|WY|DC)\s+$",
        r")",
    ))
    .expect("valid anti-prefix regex")
});

/// Phrases containing the word `code` that are NOT one-time verification codes.
static NON_OTP_CODE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:zip|postal|post|area|country|dialing|error|status|http|exit|return|promo(?:tion|tional)?|coupon|discount|voucher|referral|gift|color|colour|hex|source|qr|bar|swift|bic|iban|sort|routing|branch|product|item|sku)\s+code\b",
    )
    .expect("valid non-OTP code regex")
});

/// Extracts a one-time verification code from an email's `subject` and optional `body_or_snippet`.
///
/// Checks `subject` alone first so callers with a subject-only OTP can notify immediately without
/// waiting for body download. Falls back to `body_or_snippet`, and finally checks them together
/// when the keyword is in the subject (e.g. `"Your verification code"`) and the bare code is in
/// the body (e.g. `"482910"`).
pub fn extract(subject: &str, body_or_snippet: Option<&str>) -> Option<String> {
    if let Some(code) = extract_from_text(subject) {
        return Some(code);
    }
    let body = body_or_snippet?.trim();
    if body.is_empty() {
        return None;
    }
    if let Some(code) = extract_from_text(body) {
        return Some(code);
    }
    if has_otp_context(subject) {
        let combined = format!("{subject}\n{body}");
        return extract_from_text(&combined);
    }
    None
}

/// Extracts a one-time verification code from a single piece of text (subject, snippet, or body).
pub fn extract_from_text(text: &str) -> Option<String> {
    if text.trim().is_empty() {
        return None;
    }
    let clean = sanitize(text);

    // Priority 1: Explicit keyword <-> code adjacency patterns.
    for re in [&*DIRECT_ZH_AFTER_RE, &*DIRECT_EN_AFTER_RE, &*DIRECT_BEFORE_RE] {
        for caps in re.captures_iter(&clean) {
            let Some(full) = caps.get(0) else { continue };
            let Some(m) = caps.get(1) else { continue };
            let candidate_start = if clean[..m.start()].ends_with("G-") && m.start() >= full.start() + 2 {
                m.start() - 2
            } else {
                m.start()
            };
            if let Some(code) = validate_candidate(&clean, candidate_start, m.start(), m.end(), true) {
                return Some(code);
            }
        }
    }

    // Priority 2: Context-window scan when strong OTP keywords exist elsewhere in the text
    // (e.g. "Enter the verification code below:\n\n482910\n\nExpires in 10 minutes.").
    let keywords: Vec<(usize, usize)> = CONTEXT_RE.find_iter(&clean).map(|m| (m.start(), m.end())).collect();
    if keywords.is_empty() {
        return None;
    }

    const MAX_WINDOW_CHARS: usize = 180;
    let mut best: Option<(usize, u8, String)> = None;
    for caps in CANDIDATE_RE.captures_iter(&clean) {
        let Some(full) = caps.get(0) else { continue };
        let Some(m) = caps.get(1) else { continue };
        let Some(code) = validate_candidate(&clean, full.start(), m.start(), m.end(), false) else {
            continue;
        };

        // Measure char distance to the nearest OTP keyword, preferring candidates that appear
        // after a keyword.
        let mut min_dist = usize::MAX;
        for &(kw_start, kw_end) in &keywords {
            let dist = if m.start() >= kw_end {
                clean[kw_end..m.start()].chars().count()
            } else if kw_start >= m.end() {
                // Slightly penalize candidates before the keyword unless very close.
                clean[m.end()..kw_start].chars().count().saturating_add(12)
            } else {
                0
            };
            min_dist = min_dist.min(dist);
        }
        if min_dist > MAX_WINDOW_CHARS {
            continue;
        }
        // Prefer 6-digit pure numeric codes on ties, then other pure numeric, then alphanumeric.
        let tier = if code.bytes().all(|b| b.is_ascii_digit()) {
            if code.len() == 6 { 0 } else { 1 }
        } else {
            2
        };
        let replace = match &best {
            None => true,
            Some((best_dist, best_tier, _)) => (min_dist, tier) < (*best_dist, *best_tier),
        };
        if replace {
            best = Some((min_dist, tier, code));
        }
    }
    best.map(|(_, _, code)| code)
}

/// Whether `text` contains a strong OTP context keyword.
pub fn has_otp_context(text: &str) -> bool {
    !text.trim().is_empty() && CONTEXT_RE.is_match(&sanitize(text))
}

fn sanitize(raw: &str) -> String {
    let without_urls = URL_RE.replace_all(raw, " ");
    let without_emails = EMAIL_RE.replace_all(&without_urls, " ");
    let without_tags = HTML_TAG_RE.replace_all(&without_emails, " ");
    without_tags
        .replace("&nbsp;", " ")
        .replace("&#160;", " ")
        .replace("&amp;", "&")
        .replace("&#58;", ":")
        .replace("&#x3a;", ":")
        .replace("&#X3A;", ":")
}

/// Validates boundaries, format, and surrounding anti-context, returning the normalized OTP code.
fn validate_candidate(
    text: &str,
    outer_start: usize,
    code_start: usize,
    code_end: usize,
    direct: bool,
) -> Option<String> {
    let raw = &text[code_start..code_end];

    // Check left boundary (before `G-` if present).
    let prev_slice = &text[..outer_start];
    if let Some(prev) = prev_slice.chars().next_back() {
        if prev.is_ascii_alphanumeric() || matches!(prev, '_' | '#' | '/' | '%' | '@' | '$' | '¥' | '￥' | '€' | '£') {
            return None;
        }
        if matches!(prev, '.' | '-' | ':') {
            // Reject version numbers (`v1.2026`), decimals (`12.3456`), hyphenated ids/phones/dates
            // (`ORD-123456`, `415-555-0199`, `2026-1212`), and times (`12:3456`) when preceded by
            // an alphanumeric char. A colon after a label (`code:123456`) is fine for `direct`.
            let before_prev = prev_slice[..prev_slice.len() - prev.len_utf8()].chars().next_back();
            match prev {
                '.' | '-' if before_prev.is_some_and(|c| c.is_ascii_alphanumeric()) => return None,
                ':' if before_prev.is_some_and(|c| c.is_ascii_digit()) => return None,
                _ => {}
            }
        }
    }

    // Check right boundary.
    let next_slice = &text[code_end..];
    if let Some(next) = next_slice.chars().next() {
        if next.is_ascii_alphanumeric()
            || matches!(
                next,
                '_' | '/' | '%' | '年' | '月' | '日' | '元' | '块' | '时' | '分' | '秒' | '人' | '件' | '个' | '笔'
                    | '次' | '折' | '万' | '亿' | '°'
            )
        {
            return None;
        }
        if matches!(next, '.' | '-' | ':') {
            let after_next = next_slice[next.len_utf8()..].chars().next();
            match next {
                '.' | '-' if after_next.is_some_and(|c| c.is_ascii_alphanumeric()) => return None,
                ':' if after_next.is_some_and(|c| c.is_ascii_digit()) => return None,
                _ => {}
            }
        }
    }

    // Normalize grouped 6-digit codes (`123-456` / `123 456` -> `123456`).
    let normalized: String = raw.chars().filter(|c| !matches!(c, '-' | ' ')).collect();
    if !(4..=8).contains(&normalized.len()) {
        return None;
    }

    let all_digits = normalized.bytes().all(|b| b.is_ascii_digit());
    if all_digits {
        // Reject 4-digit years (1900..=2099) unless directly bound to an explicit OTP keyword
        // without copyright/date anti-context.
        if normalized.len() == 4
            && let Ok(year) = normalized.parse::<u16>()
            && (1900..=2099).contains(&year)
            && !direct
        {
            return None;
        }
        // Reject 8-digit calendar dates `YYYYMMDD` (e.g. `20261212`).
        if normalized.len() == 8 && is_yyyymmdd(&normalized) && !direct {
            return None;
        }
    } else {
        // Alphanumeric codes must contain both an ASCII digit and an ASCII uppercase letter.
        let has_digit = normalized.bytes().any(|b| b.is_ascii_digit());
        let has_upper = normalized.bytes().any(|b| b.is_ascii_uppercase());
        if !has_digit || !has_upper {
            return None;
        }
        if !direct && normalized.len() < 6 {
            return None;
        }
        if looks_like_unit_or_quarter(&normalized) {
            return None;
        }
        // Reject lowercase-looking or CSS hex-like contexts (`0x...`, `color: ...`).
        if prev_slice.ends_with("0x") || prev_slice.ends_with("0X") {
            return None;
        }
    }

    // Check immediate preceding clause for negative keywords (currency, order, phone, zip, date…).
    let clause = immediate_prefix_clause(prev_slice);
    // Reject non-OTP `<qualifier> code` phrases (e.g. "postal code: 94043", "error code: 5004",
    // "promo code: SAVE2026") unless an explicit verification-code keyword follows them.
    if let Some(non_otp) = NON_OTP_CODE_RE.find_iter(clause).last() {
        let after_non_otp = &clause[non_otp.end()..];
        if !CONTEXT_RE.is_match(after_non_otp) {
            return None;
        }
    }
    // If an OTP keyword appears inside this clause AFTER any negative keyword, the code belongs
    // to the OTP keyword (e.g. "Order confirmation — verification code: 482910").
    let check_slice = match CONTEXT_RE.find_iter(clause).last() {
        Some(last_kw) => &clause[last_kw.end()..],
        None => clause,
    };
    if ANTI_PREFIX_RE.is_match(check_slice) {
        return None;
    }

    // For a 4-digit year even in `direct` mode, still reject if copyright/date words appear in the
    // surrounding clause.
    if all_digits
        && normalized.len() == 4
        && let Ok(year) = normalized.parse::<u16>()
        && (1900..=2099).contains(&year)
        && ANTI_PREFIX_RE.is_match(clause)
    {
        return None;
    }

    // Reject numbers immediately followed by English time/currency/size units (`1000 USD`, `5000 ms`, `1000 px`).
    let after_trimmed = next_slice.trim_start_matches(' ');
    if starts_with_unit_word(after_trimmed) {
        return None;
    }

    Some(normalized)
}

fn immediate_prefix_clause(prev: &str) -> &str {
    // Walk back at most ~36 chars or until a clause delimiter (newline / sentence / comma).
    let mut start = prev.len();
    let mut count = 0usize;
    for (idx, ch) in prev.char_indices().rev() {
        if matches!(ch, '\n' | '\r' | '。' | '，' | '；' | '!' | '！' | '?' | '？' | ';') {
            break;
        }
        start = idx;
        count += 1;
        if count >= 36 {
            break;
        }
    }
    &prev[start..]
}

fn is_yyyymmdd(s: &str) -> bool {
    if s.len() != 8 {
        return false;
    }
    let Ok(year) = s[0..4].parse::<u16>() else { return false };
    let Ok(month) = s[4..6].parse::<u8>() else { return false };
    let Ok(day) = s[6..8].parse::<u8>() else { return false };
    (1900..=2099).contains(&year) && (1..=12).contains(&month) && (1..=31).contains(&day)
}

fn looks_like_unit_or_quarter(code: &str) -> bool {
    // `2026Q1` / `Q42026`
    if code.len() == 6
        && ((code[..4].bytes().all(|b| b.is_ascii_digit()) && code.as_bytes()[4] == b'Q' && code.as_bytes()[5].is_ascii_digit())
            || (code.as_bytes()[0] == b'Q' && code.as_bytes()[1].is_ascii_digit() && code[2..].bytes().all(|b| b.is_ascii_digit())))
    {
        return true;
    }
    // `<digits><unit>` such as `1024KB`, `5000MS`, `1200PX`, `2026TH`.
    const SUFFIXES: [&str; 12] = ["AM", "PM", "KB", "MB", "GB", "TB", "PX", "MS", "HZ", "ST", "ND", "TH"];
    for suffix in SUFFIXES {
        if let Some(prefix) = code.strip_suffix(suffix)
            && !prefix.is_empty()
            && prefix.bytes().all(|b| b.is_ascii_digit())
        {
            return true;
        }
    }
    false
}

fn starts_with_unit_word(after: &str) -> bool {
    let word: String = after.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
    if word.is_empty() {
        return false;
    }
    matches!(
        word.to_ascii_lowercase().as_str(),
        "usd" | "cny" | "rmb" | "eur" | "gbp" | "hkd" | "jpy" | "dollars" | "cents" | "px" | "em" | "rem" | "pt"
            | "kb" | "mb" | "gb" | "tb" | "ms" | "hz" | "mhz" | "ghz" | "km" | "kg" | "lbs"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_common_english_service_templates() {
        assert_eq!(
            extract("[GitHub] Please verify your device", Some("Verification code: 482910\nIf you didn't request this...")),
            Some("482910".into())
        );
        assert_eq!(
            extract("Google Verification Code", Some("G-739201 is your Google verification code.")),
            Some("739201".into())
        );
        assert_eq!(
            extract("Verify your Apple Account", Some("Your Apple ID Code is: 123456. Do not share it with anyone.")),
            Some("123456".into())
        );
        assert_eq!(
            extract("Your OpenAI code is 849-201", None),
            Some("849201".into())
        );
        assert_eq!(
            extract("Microsoft account security code", Some("Security code: 9182734")),
            Some("9182734".into())
        );
        assert_eq!(
            extract("Sign in to Linear", Some("Enter this one-time code to sign in:\n\nA7K9M2\n\nExpires in 10 minutes.")),
            Some("A7K9M2".into())
        );
        assert_eq!(
            extract("Cloudflare login", Some("Your 6-digit login code is 304 918.")),
            Some("304918".into())
        );
        // Subject carries keyword, body carries bare code.
        assert_eq!(extract("Your verification code", Some("778899")), Some("778899".into()));
        // Code directly in subject (fast path, no body needed).
        assert_eq!(extract("Your verification code is 654321", None), Some("654321".into()));
        assert_eq!(extract("482910 is your Slack confirmation code", None), Some("482910".into()));
    }

    #[test]
    fn extracts_common_chinese_service_templates() {
        assert_eq!(
            extract("阿里云身份验证", Some("【阿里云】您的验证码为：482910，5分钟内有效。")),
            Some("482910".into())
        );
        assert_eq!(
            extract("【微信】登录验证码 881234，请勿泄露给他人", None),
            Some("881234".into())
        );
        assert_eq!(
            extract("安全提醒", Some("您本次操作的邮箱校验码是 904215")),
            Some("904215".into())
        );
        assert_eq!(
            extract("安全登录", Some("482910 是您的安全验证码，10分钟内有效")),
            Some("482910".into())
        );
        assert_eq!(
            extract("动态密码通知", Some("动态密码：512098（仅用于本次登录）")),
            Some("512098".into())
        );
        assert_eq!(
            extract("招商银行", Some("【招商银行】您的验证码【662819】，请勿向任何人提供")),
            Some("662819".into())
        );
        assert_eq!(
            extract("登录提醒", Some("您的登录验证码为：K8P4M9，有效期15分钟")),
            Some("K8P4M9".into())
        );
        // Bank payment OTP containing both a currency amount and the real OTP.
        assert_eq!(
            extract("交易提醒", Some("您正在向商户支付¥1234.56元，短信验证码：884219，请勿泄露")),
            Some("884219".into())
        );
        // Subject-only Chinese OTP with parens.
        assert_eq!(extract("【飞书】482910（登录验证码）", None), Some("482910".into()));
    }

    #[test]
    fn ignores_urls_and_years_while_finding_real_otp() {
        assert_eq!(
            extract(
                "Verify your email",
                Some("Click https://example.com/verify?token=999999&uid=123456 or enter verification code 482910. © 2026 Acme Inc.")
            ),
            Some("482910".into())
        );
        assert_eq!(
            extract("Verify your account", Some("© 2026 Example Corp.\n\nYour code:\n<b>551209</b>")),
            Some("551209".into())
        );
    }

    #[test]
    fn rejects_common_false_positives() {
        // Years
        assert_eq!(extract("Annual Report 2026", Some("Copyright 2026 GitHub, Inc.")), None);
        assert_eq!(extract("2026年财务报告", Some("请查收2025年及2026年度总结")), None);
        // Currency / receipts
        assert_eq!(extract("Your receipt for $1234.56", Some("Order total: USD 12500")), None);
        assert_eq!(extract("支付成功通知", Some("您已支付¥4829元，实付金额：1999元")), None);
        // Dates
        assert_eq!(extract("Meeting on 2026-12-12", Some("Invoice date 12/13/2026, updated 2026.12.12")), None);
        // Postal codes & addresses
        assert_eq!(extract("Shipping address", Some("1600 Amphitheatre Pkwy, Mountain View, CA 94043")), None);
        assert_eq!(extract("地址确认", Some("北京市海淀区，邮编：100080")), None);
        // Orders & tracking numbers
        assert_eq!(extract("Order #1234567890 shipped", Some("Tracking: SF1234567890123, Order ID: ORD-884210")), None);
        assert_eq!(extract("发货通知", Some("您的订单号 20261212000188 已发货，运单号：884210")), None);
        assert_eq!(extract("Invoice #482910", Some("Please pay invoice #482910 by Friday.")), None);
        // CSS & hex colors
        assert_eq!(extract("Design tokens", Some("background-color: #1a2b3c; color: #ff00aa; border: 1px solid #334455;")), None);
        // Phone numbers
        assert_eq!(extract("Support", Some("Call us at 415-555-0199 or 客服电话：400-800-1234")), None);
        // GitHub PR / commit notifications without OTP
        assert_eq!(extract("[mailstream] Fix sync (#1234)", Some("Commit a1b2c3d4 merged into main.")), None);
        // Email address with digits
        assert_eq!(extract("Welcome", Some("Signed up as user482910@gmail.com")), None);
        // Non-OTP `<qualifier> code` false positives
        assert_eq!(extract("Address update", Some("Your postal code is 94043 and zip code: 10001.")), None);
        assert_eq!(extract("Special offer", Some("Use promo code: SAVE2026 or coupon code: 482910 at checkout!")), None);
        assert_eq!(extract("Build failed", Some("Process exited with error code: 5004 and status code: 4004.")), None);
        assert_eq!(extract("Theme palette", Some("Primary color code: 1A2B3C")), None);
        assert_eq!(extract("Wire transfer", Some("Routing code: 021000021, sort code: 401234")), None);
    }
}
