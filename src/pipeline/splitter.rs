//! LLM 토큰 스트림 → 문장 단위 분할.
//!
//! 토큰은 글자 중간에서도 잘려 오므로 버퍼에 모아 두고 문장 경계가 확정되는 즉시 내보낸다.
//! - 경계: `?` `!` `…` `。`, 줄바꿈, 그리고 소수점이 아닌 `.`
//! - 경계 뒤의 닫는 따옴표·괄호와 연속 문장부호(`?!`, `...`)는 앞 문장에 포함한다.
//!   그래서 문장부호가 버퍼 끝에 있으면 다음 글자가 올 때까지(토큰 하나) 기다린다.
//!   이 대기 덕분에 `3.` 뒤에 숫자가 이어지는 소수도 구분된다.
//! - 첫 조각 빠른 분할(선택): 첫 문장이 끝나기 전이라도 `min_chars` 이상이면 쉼표에서 끊는다.
//!   첫 음성까지의 시간을 줄이기 위함.
//! - 경계 없이 `max_chars`를 넘으면 마지막 공백에서 강제로 끊는다.

const CLOSERS: &[char] = &['"', '\'', '”', '’', ')', ']', '}', '」', '』', '》', '〉'];

pub struct SentenceSplitter {
    buf: String,
    emitted_any: bool,
    /// 첫 조각을 쉼표에서 끊는 최소 글자 수 (None = 사용 안 함)
    first_split_min_chars: Option<usize>,
    max_chars: usize,
}

impl SentenceSplitter {
    pub fn new(first_split_min_chars: Option<usize>, max_chars: usize) -> Self {
        Self {
            buf: String::new(),
            emitted_any: false,
            first_split_min_chars,
            max_chars: max_chars.max(10),
        }
    }

    /// 토큰을 추가하고, 확정된 문장들을 돌려준다.
    pub fn push(&mut self, token: &str) -> Vec<String> {
        self.buf.push_str(token);
        let mut out = vec![];
        while let Some(end) = self.find_boundary() {
            let sentence: String = self.buf.drain(..end).collect();
            self.trim_start();
            if let Some(s) = clean(&sentence) {
                self.emitted_any = true;
                out.push(s);
            }
        }
        out
    }

    /// 스트림이 끝났을 때 남은 텍스트를 마지막 문장으로 돌려준다.
    pub fn finish(&mut self) -> Option<String> {
        let rest = std::mem::take(&mut self.buf);
        clean(&rest)
    }

    fn trim_start(&mut self) {
        let skip = self.buf.len() - self.buf.trim_start().len();
        self.buf.drain(..skip);
    }

    /// 버퍼 안에서 확정된 첫 문장 경계(바이트 위치, 경계 문자 포함)를 찾는다.
    fn find_boundary(&self) -> Option<usize> {
        let chars: Vec<(usize, char)> = self.buf.char_indices().collect();
        let end_of = |k: usize| chars.get(k).map_or(self.buf.len(), |(i, _)| *i);

        for k in 0..chars.len() {
            let (_, c) = chars[k];
            match c {
                '?' | '!' | '…' | '。' | '.' => {
                    if c == '.'
                        && k > 0
                        && chars[k - 1].1.is_ascii_digit()
                        && chars.get(k + 1).is_some_and(|(_, n)| n.is_ascii_digit())
                    {
                        continue; // 소수점 "3.5"
                    }
                    let end = self.extend_over_trailing(&chars, k + 1);
                    if end == chars.len() {
                        return None; // 뒤에 닫는 기호·숫자가 더 올 수 있으니 다음 토큰까지 대기
                    }
                    return Some(end_of(end));
                }
                '\n' => return Some(end_of(k + 1)),
                ',' if !self.emitted_any => {
                    if let Some(min) = self.first_split_min_chars
                        && k + 1 >= min
                    {
                        return Some(end_of(k + 1));
                    }
                }
                _ => {}
            }
        }

        if chars.len() > self.max_chars {
            // 경계 없이 너무 길면 max_chars 이전의 마지막 공백에서 끊는다.
            let cut = chars[..self.max_chars]
                .iter()
                .rposition(|(_, c)| c.is_whitespace())
                .unwrap_or(self.max_chars);
            return Some(end_of(cut.max(1)));
        }
        None
    }

    /// 경계 뒤에 이어지는 문장부호와 닫는 기호를 앞 문장에 포함시킨다.
    fn extend_over_trailing(&self, chars: &[(usize, char)], mut k: usize) -> usize {
        while let Some((_, c)) = chars.get(k) {
            if matches!(c, '.' | '?' | '!' | '…') || CLOSERS.contains(c) {
                k += 1;
            } else {
                break;
            }
        }
        k
    }
}

/// 앞뒤 공백을 정리하고, 읽을 글자(문자·숫자)가 없는 조각은 버린다.
fn clean(s: &str) -> Option<String> {
    let t = s.trim();
    t.chars()
        .any(|c| c.is_alphanumeric())
        .then(|| t.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split_tokens(tokens: &[&str], first_split: Option<usize>, max: usize) -> Vec<String> {
        let mut s = SentenceSplitter::new(first_split, max);
        let mut out = vec![];
        for t in tokens {
            out.extend(s.push(t));
        }
        out.extend(s.finish());
        out
    }

    fn split(text: &str) -> Vec<String> {
        // 한 글자씩 토큰으로 넣어 토큰 경계와 무관하게 동작하는지 확인
        let tokens: Vec<String> = text.chars().map(|c| c.to_string()).collect();
        let refs: Vec<&str> = tokens.iter().map(String::as_str).collect();
        split_tokens(&refs, None, 200)
    }

    #[test]
    fn splits_korean_sentences() {
        assert_eq!(
            split("안녕하세요. 무엇을 도와드릴까요? 좋아요!"),
            vec!["안녕하세요.", "무엇을 도와드릴까요?", "좋아요!"]
        );
    }

    #[test]
    fn keeps_decimals_together() {
        assert_eq!(
            split("금리는 3.5%입니다. 다음은 2.0 버전이에요."),
            vec!["금리는 3.5%입니다.", "다음은 2.0 버전이에요."]
        );
    }

    #[test]
    fn waits_when_digit_dot_is_at_token_end() {
        let mut s = SentenceSplitter::new(None, 200);
        assert!(s.push("금리는 3.").is_empty()); // 소수인지 아직 모름
        assert!(s.push("5%예요").is_empty());
        assert_eq!(s.push(". 끝"), vec!["금리는 3.5%예요."]);
        assert_eq!(s.finish(), Some("끝".into()));
    }

    #[test]
    fn number_then_period_ends_sentence_when_next_is_not_digit() {
        assert_eq!(split("총 3. 그리고 끝."), vec!["총 3.", "그리고 끝."]);
    }

    #[test]
    fn trailing_punctuation_and_closers_stay_with_sentence() {
        assert_eq!(
            split("정말요?! \"좋아요.\" 그럼요... 네."),
            vec!["정말요?!", "\"좋아요.\"", "그럼요...", "네."]
        );
    }

    #[test]
    fn newline_is_boundary() {
        assert_eq!(split("첫째 줄\n둘째 줄"), vec!["첫째 줄", "둘째 줄"]);
    }

    #[test]
    fn drops_fragments_without_letters() {
        assert_eq!(split("네. . ! 좋아요."), vec!["네.", "좋아요."]);
    }

    #[test]
    fn first_fragment_can_split_at_comma() {
        let text = "요청하신 내용을 정리해 보면, 먼저 설정을 확인하고, 결제를 등록하세요.";
        let tokens: Vec<String> = text.chars().map(|c| c.to_string()).collect();
        let refs: Vec<&str> = tokens.iter().map(String::as_str).collect();
        // 첫 조각만 쉼표에서 끊고, 이후는 문장 단위
        assert_eq!(
            split_tokens(&refs, Some(10), 200),
            vec![
                "요청하신 내용을 정리해 보면,",
                "먼저 설정을 확인하고, 결제를 등록하세요."
            ]
        );
        // 너무 짧은 첫 쉼표에서는 끊지 않음
        assert_eq!(
            split_tokens(&["네, 알겠습니다."], Some(10), 200),
            vec!["네, 알겠습니다."]
        );
    }

    #[test]
    fn long_text_without_boundary_is_cut_at_whitespace() {
        let text = "가나다 라마바 사아자 차카타 파하";
        assert_eq!(
            split_tokens(&[text], None, 12),
            vec!["가나다 라마바 사아자", "차카타 파하"]
        );
    }
}
