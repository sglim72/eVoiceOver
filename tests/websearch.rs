//! 웹 검색: 명시적 검색 요청이면 "검색해 볼게요."를 먼저 내보내고, 검색 결과를 시스템 프롬프트 뒤에 붙인다.

mod common;

use std::sync::{Arc, Mutex};

use common::{FakeLlm, TestApp};
use evoiceover::llm::Role;
use evoiceover::websearch::{Hit, Outcome, SearchBackend, WebSearch};
use futures_util::future::BoxFuture;
use serde_json::json;

/// 받은 검색어를 기록하고 정해진 결과를 돌려주는 가짜 검색기
struct FakeSearch {
    queries: Mutex<Vec<String>>,
    outcome: Outcome,
}

impl SearchBackend for FakeSearch {
    fn search<'a>(&'a self, q: &'a str) -> BoxFuture<'a, Outcome> {
        self.queries.lock().unwrap().push(q.to_string());
        let o = self.outcome.clone();
        Box::pin(async move { o })
    }
}

async fn app_with_search(outcome: Outcome) -> (TestApp, Arc<FakeLlm>, Arc<FakeSearch>) {
    let llm = FakeLlm::new(vec!["동결됐어요."]);
    let mut app = TestApp::admin(llm.clone()).await;
    let search = Arc::new(FakeSearch {
        queries: Mutex::new(vec![]),
        outcome,
    });
    app.state.web_search = Arc::new(WebSearch::new(Some(search.clone())));
    (app, llm, search)
}

fn last_system(llm: &FakeLlm) -> String {
    let received = llm.received.lock().unwrap();
    let msgs = received.last().unwrap();
    assert_eq!(msgs[0].role, Role::System);
    msgs[0].content.clone()
}

fn hits() -> Outcome {
    Outcome::Results(vec![Hit {
        title: "기준금리 동결".into(),
        snippet: "한국은행이 기준금리를 동결했다".into(),
    }])
}

#[tokio::test]
async fn search_request_speaks_first_then_answers_from_results() {
    let (app, llm, search) = app_with_search(hits()).await;
    let user = app.user_of("plain").await;

    let (status, body) = user
        .send(user.post(
            "/chat/voice",
            json!({"message": "요즘 기준금리 010-1234-5678 검색해줘"}),
        ))
        .await;
    assert_eq!(status, 200, "{body}");
    // 첫 음성은 검색 안내 문장
    let first_audio = body
        .lines()
        .find(|l| l.starts_with("data:") && l.contains("wav_base64"))
        .unwrap();
    assert!(first_audio.contains(r#""seq":0"#), "{first_audio}");
    assert!(first_audio.contains("검색해 볼게요."), "{first_audio}");
    assert!(body.contains(r#""search_ms":"#), "{body}");

    // 검색기에는 요청 표현과 전화번호를 뺀 검색어만
    assert_eq!(*search.queries.lock().unwrap(), vec!["요즘 기준금리"]);
    let sys = last_system(&llm);
    assert!(
        sys.starts_with(&format!(
            "{}\n\n[참고 정보: 웹 검색]",
            common::base_system()
        )),
        "{sys}"
    );
    assert!(sys.contains("1. 제목: 기준금리 동결"), "{sys}");

    // 검색 결과는 저장하지 않는다 (질문과, 안내 문장을 포함한 답만)
    let (_, conv) = user.send(user.get("/conversation")).await;
    assert!(conv.contains("검색해 볼게요. 동결됐어요."), "{conv}");
    assert!(!conv.contains("참고 정보"), "{conv}");
    assert!(!conv.contains("한국은행"), "{conv}");
}

#[tokio::test]
async fn non_requests_and_weather_do_not_search() {
    let (mut app, llm, search) = app_with_search(hits()).await;
    for msg in ["요즘 기준금리 어때?", "검색하는 방법 알려줘"] {
        let (status, _) = app.send(app.post("/chat", json!({"message": msg}))).await;
        assert_eq!(status, 200);
        assert_eq!(last_system(&llm), common::base_system(), "{msg}");
    }
    // 날씨 질문은 기상청 자료로 답한다 (날씨 기능이 꺼져 있어도 검색으로 넘기지 않음은 아래에서 확인)
    app.state.weather = Arc::new(evoiceover::weather::Weather::new(Some(Arc::new(NoWeather))));
    let (_, body) = app
        .send(app.post("/chat", json!({"message": "내일 날씨 검색해줘"})))
        .await;
    assert!(!body.contains("검색해 볼게요"), "{body}");
    assert!(search.queries.lock().unwrap().is_empty());
}

struct NoWeather;

impl evoiceover::weather::WeatherProvider for NoWeather {
    fn fetch(
        &self,
        _: evoiceover::weather::regions::Grid,
        _: evoiceover::weather::Kst,
    ) -> BoxFuture<'_, Result<evoiceover::weather::Report, evoiceover::weather::WeatherError>> {
        Box::pin(async { Err(evoiceover::weather::WeatherError::Http("x".into())) })
    }
}

#[tokio::test]
async fn bare_request_asks_what_to_search() {
    let (app, llm, search) = app_with_search(hits()).await;
    let (_, body) = app
        .send(app.post("/chat", json!({"message": "검색해 줘"})))
        .await;
    assert!(!body.contains("검색해 볼게요"), "{body}");
    assert!(last_system(&llm).contains("무엇을 검색할지 짧게 되물어라"));
    assert!(search.queries.lock().unwrap().is_empty());
}

#[tokio::test]
async fn failure_tells_model_not_to_guess() {
    let (app, llm, _) = app_with_search(Outcome::Failed).await;
    let (status, _) = app
        .send(app.post("/chat", json!({"message": "환율 찾아봐"})))
        .await;
    assert_eq!(status, 200);
    assert!(last_system(&llm).contains("지금은 검색할 수 없다고"));
}
