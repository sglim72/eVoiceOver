//! 숫자 → 한글 읽기.
//!
//! - 기본은 한자어 수사: 12345 → 만이천삼백사십오, 3.5 → 삼 점 오
//! - 고유어 단위(개, 명, 살, 시 …) 앞의 1~99는 고유어: 3개 → 세개, 20살 → 스무살
//! - 번호(앞에 "번호", 4자리 이상 + "번", 0으로 시작)와 전화번호는 한 자리씩: 12345 → 일이삼사오
//! - 날짜(2026.11.22), 시각(15:30), 범위(3~5개), 단위(km, GB, %)도 처리한다.

use std::sync::LazyLock;

use regex::{Captures, Regex};

const SINO_DIGITS: [&str; 10] = ["영", "일", "이", "삼", "사", "오", "육", "칠", "팔", "구"];
const DIGIT_BY_DIGIT: [&str; 10] = ["공", "일", "이", "삼", "사", "오", "육", "칠", "팔", "구"];

/// 앞의 숫자를 고유어로 읽는 단위 (1~99에 한함). 긴 것부터 매칭되도록 정렬해 둔다.
const NATIVE_COUNTERS: [&str; 17] = [
    "번째", "시간", "군데", "켤레", "가지", "마리", "시", "개", "명", "살", "잔", "권", "장", "곳",
    "달", "병", "벌",
];

/// 숫자 바로 뒤에 붙는 단위 기호 → 한글 읽기
const UNITS: [(&str, &str); 22] = [
    ("km", "킬로미터"),
    ("cm", "센티미터"),
    ("mm", "밀리미터"),
    ("kg", "킬로그램"),
    ("mg", "밀리그램"),
    ("ml", "밀리리터"),
    ("mL", "밀리리터"),
    ("TB", "테라바이트"),
    ("GB", "기가바이트"),
    ("MB", "메가바이트"),
    ("KB", "킬로바이트"),
    ("GHz", "기가헤르츠"),
    ("MHz", "메가헤르츠"),
    ("kHz", "킬로헤르츠"),
    ("Hz", "헤르츠"),
    ("m", "미터"),
    ("g", "그램"),
    ("L", "리터"),
    ("%", "퍼센트"),
    ("℃", "도"),
    ("°C", "도"),
    ("°", "도"),
];

pub fn normalize_numbers(text: &str) -> String {
    let t = phone_numbers(text);
    let t = dates(&t);
    let t = times(&t);
    let t = ranges(&t);
    numbers(&t)
}

/// 010-1234-5678 → 공일공 일이삼사 오육칠팔
fn phone_numbers(text: &str) -> String {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(^|[^\d-])(0\d{1,2})-(\d{3,4})-(\d{4})").unwrap());
    RE.replace_all(text, |c: &Captures| {
        format!(
            "{}{} {} {}",
            &c[1],
            digit_by_digit(&c[2]),
            digit_by_digit(&c[3]),
            digit_by_digit(&c[4])
        )
    })
    .into_owned()
}

/// 2026.11.22 / 2026-11-22 / 2026/11/22 → 2026년 11월 22일
fn dates(text: &str) -> String {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(\d{4})[./-](\d{1,2})[./-](\d{1,2})\.?").unwrap());
    RE.replace_all(text, |c: &Captures| {
        format!(
            "{}년 {}월 {}일",
            &c[1],
            strip_zeros(&c[2]),
            strip_zeros(&c[3])
        )
    })
    .into_owned()
}

/// "05" → "5" (0으로 시작하는 숫자는 번호로 읽히므로 날짜·시각에서는 제거)
fn strip_zeros(s: &str) -> &str {
    let t = s.trim_start_matches('0');
    if t.is_empty() { "0" } else { t }
}

/// 15:30 → 15시 30분, 9:00 → 9시
fn times(text: &str) -> String {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d{1,2}):(\d{2})").unwrap());
    RE.replace_all(text, |c: &Captures| {
        let (h, m) = (strip_zeros(&c[1]), strip_zeros(&c[2]));
        if m == "0" {
            format!("{h}시")
        } else {
            format!("{h}시 {m}분")
        }
    })
    .into_owned()
}

/// 3~5개 → 3개에서 5개 (왼쪽 숫자도 같은 단위로 읽히도록 단위를 복사), 3~5 → 3에서 5
fn ranges(text: &str) -> String {
    static WITH_COUNTER: LazyLock<Regex> = LazyLock::new(|| {
        let counters = NATIVE_COUNTERS.join("|");
        Regex::new(&format!(r"(\d+)\s*~\s*(\d+)\s?({counters})")).unwrap()
    });
    static PLAIN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d)\s*~\s*(\d)").unwrap());
    let t = WITH_COUNTER.replace_all(text, "${1}${3}에서 ${2}${3}");
    PLAIN.replace_all(&t, "${1}에서 ${2}").into_owned()
}

fn numbers(text: &str) -> String {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(\d{1,3}(?:,\d{3})+|\d+)(?:\.(\d+))?( ?)([A-Za-z]+|%|℃|°C|°)?").unwrap()
    });
    RE.replace_all(text, |c: &Captures| {
        let whole = c.get(0).unwrap();
        let raw_int = &c[1];
        let int = raw_int.replace(',', "");
        let frac = c.get(2).map(|m| m.as_str());
        let space = &c[3];
        let unit = c.get(4).map(|m| m.as_str());
        let before = &text[..whole.start()];
        let num_end = c.get(2).unwrap_or(c.get(1).unwrap()).end();
        let after_num = &text[num_end..];

        let known_unit = unit.and_then(|u| UNITS.iter().find(|(k, _)| *k == u).map(|(_, v)| *v));
        let counter = if unit.is_none() {
            NATIVE_COUNTERS
                .iter()
                .find(|k| after_num.trim_start_matches(' ').starts_with(*k))
                .copied()
        } else {
            None
        };
        let after_trim = after_num.trim_start();
        let is_id = frac.is_none()
            && !raw_int.contains(',')
            && ((int.len() > 1 && int.starts_with('0'))
                || int.len() > 16
                || (int.len() >= 4
                    && after_trim.starts_with('번')
                    && !after_trim.starts_with("번째"))
                || before.trim_end().ends_with("번호"));

        let reading = if is_id {
            digit_by_digit(&int)
        } else {
            let n: u64 = int.parse().unwrap_or(0);
            match (frac, counter) {
                (Some(f), _) => format!("{} 점 {}", sino(n), sino_digits(f)),
                (None, Some(k)) => read_with_counter(n, k),
                (None, None) if after_trim.starts_with('월') => month(n),
                (None, None) => sino(n),
            }
        };

        match (known_unit, unit) {
            (Some(kor), _) => format!("{reading} {kor}"),
            (None, Some(u)) => format!("{reading}{space}{u}"),
            (None, None) => format!("{reading}{space}"),
        }
    })
    .into_owned()
}

fn read_with_counter(n: u64, counter: &str) -> String {
    match counter {
        "번째" if n == 1 => "첫".into(),
        "시" if (1..=12).contains(&n) => native(n, true),
        "시" => sino(n),
        _ if (1..=99).contains(&n) => native(n, true),
        _ => sino(n),
    }
}

/// 6월 → 유월, 10월 → 시월
fn month(n: u64) -> String {
    match n {
        6 => "유".into(),
        10 => "시".into(),
        _ => sino(n),
    }
}

/// 한자어 수사: 0 → 영, 10 → 십, 12345 → 만이천삼백사십오, 100000000 → 일억
pub fn sino(n: u64) -> String {
    if n == 0 {
        return "영".into();
    }
    const BIG: [&str; 5] = ["", "만", "억", "조", "경"];
    let mut groups = vec![];
    let mut x = n;
    while x > 0 {
        groups.push((x % 10000) as usize);
        x /= 10000;
    }
    let mut out = String::new();
    for (i, &g) in groups.iter().enumerate().rev() {
        if g == 0 {
            continue;
        }
        // "만"은 "일만"이라고 하지 않는다. (억, 조는 "일억", "일조")
        if !(i == 1 && g == 1) {
            out.push_str(&sino_under_10000(g));
        }
        out.push_str(BIG[i]);
    }
    out
}

fn sino_under_10000(g: usize) -> String {
    let mut s = String::new();
    for (d, unit) in [
        (g / 1000, "천"),
        (g / 100 % 10, "백"),
        (g / 10 % 10, "십"),
        (g % 10, ""),
    ] {
        if d == 0 {
            continue;
        }
        if !(d == 1 && !unit.is_empty()) {
            s.push_str(SINO_DIGITS[d]);
        }
        s.push_str(unit);
    }
    s
}

/// 고유어 수사 (1~99). `determiner`=true 이면 단위 앞 형태: 한, 두, 세, 네, 스무
fn native(n: u64, determiner: bool) -> String {
    const TENS: [&str; 10] = [
        "", "열", "스물", "서른", "마흔", "쉰", "예순", "일흔", "여든", "아흔",
    ];
    const ONES: [&str; 10] = [
        "", "하나", "둘", "셋", "넷", "다섯", "여섯", "일곱", "여덟", "아홉",
    ];
    const ONES_DET: [&str; 10] = [
        "", "한", "두", "세", "네", "다섯", "여섯", "일곱", "여덟", "아홉",
    ];
    let (t, o) = ((n / 10) as usize, (n % 10) as usize);
    let tens = if determiner && t == 2 && o == 0 {
        "스무"
    } else {
        TENS[t]
    };
    let ones = if determiner { ONES_DET[o] } else { ONES[o] };
    format!("{tens}{ones}")
}

fn digit_by_digit(s: &str) -> String {
    s.bytes()
        .map(|b| DIGIT_BY_DIGIT[(b - b'0') as usize])
        .collect()
}

fn sino_digits(s: &str) -> String {
    s.bytes()
        .map(|b| SINO_DIGITS[(b - b'0') as usize])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sino_numbers() {
        for (n, s) in [
            (0, "영"),
            (1, "일"),
            (10, "십"),
            (11, "십일"),
            (100, "백"),
            (1000, "천"),
            (2026, "이천이십육"),
            (10000, "만"),
            (12345, "만이천삼백사십오"),
            (20000, "이만"),
            (100_000_000, "일억"),
            (1_0000_0001, "일억일"),
        ] {
            assert_eq!(sino(n), s, "{n}");
        }
    }

    #[test]
    fn native_numbers() {
        assert_eq!(native(1, true), "한");
        assert_eq!(native(20, true), "스무");
        assert_eq!(native(20, false), "스물");
        assert_eq!(native(25, true), "스물다섯");
        assert_eq!(native(99, true), "아흔아홉");
    }

    #[test]
    fn numbers_in_context() {
        for (input, expected) in [
            ("3시 30분", "세시 삼십분"),
            ("13시", "십삼시"),
            ("15:30", "십오시 삼십분"),
            ("9:00에", "아홉시에"),
            ("2시간", "두시간"),
            ("사과 3개", "사과 세개"),
            ("100개", "백개"),
            ("20살", "스무살"),
            ("1번째", "첫번째"),
            ("2번째", "두번째"),
            ("3번 출구", "삼번 출구"),
            ("주문 번호 12345", "주문 번호 일이삼사오"),
            ("12345번", "일이삼사오번"),
            ("0123", "공일이삼"),
            ("15,000원", "만오천원"),
            ("6월 10월 11월", "유월 시월 십일월"),
            ("2026.11.22", "이천이십육년 십일월 이십이일"),
            ("2026-05-03", "이천이십육년 오월 삼일"),
            ("09:05", "아홉시 오분"),
            ("3.14", "삼 점 일사"),
            ("3.5%", "삼 점 오 퍼센트"),
            ("50 %", "오십 퍼센트"),
            ("5km를", "오 킬로미터를"),
            ("8GB", "팔 기가바이트"),
            ("18℃", "십팔 도"),
            ("3~5개", "세개에서 다섯개"),
            ("3~5", "삼에서 오"),
            ("010-1234-5678", "공일공 일이삼사 오육칠팔"),
            ("3 Apples", "삼 Apples"),
        ] {
            assert_eq!(normalize_numbers(input), expected, "input: {input}");
        }
    }
}
