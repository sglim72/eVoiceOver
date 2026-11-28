//! TTS 입력 텍스트 전처리.
//!
//! Supertonic은 발음 규칙 없이 글자를 그대로 읽으므로 영어 단어와 숫자를 제대로 읽지 못한다
//! (1단계 PoC). 합성 전에 한글 발음으로 바꾼다.
//!
//! 순서: 마크다운·이모지·URL 정리 → 숫자 읽기 → 영어 발음 → 공백 정리

mod english;
mod number;

use std::sync::LazyLock;

use regex::Regex;

pub use english::normalize_english;
pub use number::normalize_numbers;

pub fn normalize(text: &str) -> String {
    let t = cleanup(text);
    let t = normalize_numbers(&t);
    let t = normalize_english(&t);
    finish(&t)
}

fn cleanup(text: &str) -> String {
    static URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"https?://\S+").unwrap());
    static LIST_MARK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^\s*(?:[-*•]|\d{1,2}\.|#{1,6})\s+").unwrap());
    static MARKUP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\*+|_{2,}|`+").unwrap());

    let t = URL.replace_all(text, " 링크 ");
    let t = LIST_MARK.replace_all(&t, "");
    let t = MARKUP.replace_all(&t, "");
    t.chars()
        .filter(|c| !is_emoji(*c))
        .map(|c| if c == '&' { '앤' } else { c })
        .collect()
}

fn finish(text: &str) -> String {
    static WS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());
    let t = text.replace('~', " ");
    WS.replace_all(&t, " ").trim().to_string()
}

fn is_emoji(c: char) -> bool {
    matches!(c as u32,
        0x1F000..=0x1FAFF   // 이모지, 기호, 그림 문자
        | 0x2600..=0x27BF   // 기타 기호, 딩뱃
        | 0xFE00..=0xFE0F   // variation selector
        | 0x200D            // zero width joiner
    )
}

#[cfg(test)]
mod tests {
    use super::normalize;

    #[test]
    fn normalizes_mixed_sentences() {
        let cases = [
            (
                "주문 번호 12345번은 2026년 11월 22일 오후 3시 30분에 배송될 예정입니다.",
                "주문 번호 일이삼사오번은 이천이십육년 십일월 이십이일 오후 세시 삼십분에 배송될 예정입니다.",
            ),
            (
                "이 기능은 API를 통해 호출되며, JSON 형식으로 결과를 반환합니다.",
                "이 기능은 에이피아이를 통해 호출되며, 제이슨 형식으로 결과를 반환합니다.",
            ),
            (
                "Google Chrome이나 Microsoft Edge 브라우저에서 접속해 주세요.",
                "구글 크롬이나 마이크로소프트 엣지 브라우저에서 접속해 주세요.",
            ),
            (
                "**중요**: 고객센터 010-1234-5678로 연락 주세요 😀",
                "중요: 고객센터 공일공 일이삼사 오육칠팔로 연락 주세요",
            ),
            (
                "자세한 내용은 https://example.com/a?b=1 을 참고하세요.",
                "자세한 내용은 링크 을 참고하세요.",
            ),
            ("- 첫째 항목\n- 둘째 항목", "첫째 항목 둘째 항목"),
            ("R&D 부서", "알앤디 부서"),
        ];
        for (input, expected) in cases {
            assert_eq!(normalize(input), expected, "input: {input}");
        }
    }
}
