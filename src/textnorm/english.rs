//! 영어 → 한글 발음.
//!
//! 1. 사전에 있는 단어는 사전 발음 (대소문자 무시): JSON → 제이슨, Google → 구글
//! 2. 사전에 없는 대문자 약어(6자 이하)는 알파벳 이름으로: API → 에이피아이
//! 3. 그 외 단어는 그대로 둔다 (TTS가 읽을 수 있는 만큼 읽음).
//!
//! LLM 시스템 프롬프트가 영어를 한글로 풀어 쓰게 하므로, 여기서는 남은 것만 처리한다.
//! 사전에 없는 단어는 debug 로그로 남겨 사전 보강에 쓴다.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::{Captures, Regex};

const LETTERS: [&str; 26] = [
    "에이",
    "비",
    "씨",
    "디",
    "이",
    "에프",
    "지",
    "에이치",
    "아이",
    "제이",
    "케이",
    "엘",
    "엠",
    "엔",
    "오",
    "피",
    "큐",
    "알",
    "에스",
    "티",
    "유",
    "브이",
    "더블유",
    "엑스",
    "와이",
    "제트",
];

/// 단어로 읽는 영어 (소문자 키)
const DICT: &[(&str, &str)] = &[
    ("json", "제이슨"),
    ("google", "구글"),
    ("chrome", "크롬"),
    ("microsoft", "마이크로소프트"),
    ("edge", "엣지"),
    ("windows", "윈도우"),
    ("apple", "애플"),
    ("iphone", "아이폰"),
    ("ipad", "아이패드"),
    ("android", "안드로이드"),
    ("samsung", "삼성"),
    ("galaxy", "갤럭시"),
    ("kakao", "카카오"),
    ("kakaotalk", "카카오톡"),
    ("naver", "네이버"),
    ("youtube", "유튜브"),
    ("rust", "러스트"),
    ("python", "파이썬"),
    ("java", "자바"),
    ("javascript", "자바스크립트"),
    ("ollama", "올라마"),
    ("linux", "리눅스"),
    ("server", "서버"),
    ("stream", "스트림"),
    ("streaming", "스트리밍"),
    ("email", "이메일"),
    ("mail", "메일"),
    ("app", "앱"),
    ("web", "웹"),
    ("wifi", "와이파이"),
    ("ok", "오케이"),
    ("okay", "오케이"),
    ("login", "로그인"),
    ("logout", "로그아웃"),
    ("password", "패스워드"),
    ("click", "클릭"),
    ("chat", "챗"),
    ("chatbot", "챗봇"),
    ("data", "데이터"),
    ("cloud", "클라우드"),
    ("file", "파일"),
    ("update", "업데이트"),
    ("error", "에러"),
    ("model", "모델"),
    ("token", "토큰"),
    ("browser", "브라우저"),
    ("internet", "인터넷"),
    ("online", "온라인"),
    ("offline", "오프라인"),
    ("mobile", "모바일"),
    ("nasa", "나사"),
];

static DICT_MAP: LazyLock<HashMap<&'static str, &'static str>> =
    LazyLock::new(|| DICT.iter().copied().collect());

pub fn normalize_english(text: &str) -> String {
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z]+").unwrap());
    WORD.replace_all(text, |c: &Captures| {
        let w = &c[0];
        if let Some(k) = DICT_MAP.get(w.to_ascii_lowercase().as_str()) {
            return (*k).to_string();
        }
        if w.len() <= 6 && w.bytes().all(|b| b.is_ascii_uppercase()) {
            return spell(w);
        }
        tracing::debug!(word = w, "영어 발음 사전에 없는 단어");
        w.to_string()
    })
    .into_owned()
}

fn spell(w: &str) -> String {
    w.bytes()
        .map(|b| LETTERS[(b.to_ascii_uppercase() - b'A') as usize])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_words() {
        for (input, expected) in [
            ("API를 통해 JSON으로", "에이피아이를 통해 제이슨으로"),
            ("Google Chrome", "구글 크롬"),
            ("Rust와 Ollama", "러스트와 올라마"),
            ("SQL 쿼리", "에스큐엘 쿼리"),
            ("MP삼", "엠피삼"),
            ("Kubernetes 클러스터", "Kubernetes 클러스터"),
        ] {
            assert_eq!(normalize_english(input), expected, "input: {input}");
        }
    }
}
