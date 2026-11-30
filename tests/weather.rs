//! 날씨 질문: 서버가 기상청 자료를 시스템 프롬프트 뒤에 붙인다 (가짜 자료 출처로 확인).

mod common;

use std::sync::{Arc, Mutex};

use axum::http::Method;
use common::{FakeLlm, TestApp};
use evoiceover::llm::Role;
use evoiceover::weather::regions::Grid;
use evoiceover::weather::{
    Current, Kst, REGION_KEY, Report, Weather, WeatherError, WeatherProvider,
};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};

/// 요청받은 격자를 기록하고 정해진 자료를 돌려주는 가짜 기상청
struct FakeKma {
    grids: Mutex<Vec<Grid>>,
    fail: bool,
}

impl WeatherProvider for FakeKma {
    fn fetch(&self, grid: Grid, _now: Kst) -> BoxFuture<'_, Result<Report, WeatherError>> {
        self.grids.lock().unwrap().push(grid);
        let fail = self.fail;
        Box::pin(async move {
            if fail {
                return Err(WeatherError::Http("timeout".into()));
            }
            Ok(Report {
                current: Some(Current {
                    hour: 16,
                    temp: Some(12.5),
                    humidity: Some(40.0),
                    wind: Some(3.0),
                    rain_1h: None,
                    precip: None,
                }),
                days: vec![],
            })
        })
    }
}

async fn app_with_weather(fail: bool) -> (TestApp, Arc<FakeLlm>, Arc<FakeKma>) {
    let llm = FakeLlm::new(vec!["맑아요."]);
    let mut app = TestApp::admin(llm.clone()).await;
    let kma = Arc::new(FakeKma {
        grids: Mutex::new(vec![]),
        fail,
    });
    app.state.weather = Arc::new(Weather::new(Some(kma.clone())));
    (app, llm, kma)
}

fn last_system(llm: &FakeLlm) -> String {
    let received = llm.received.lock().unwrap();
    let msgs = received.last().unwrap();
    assert_eq!(msgs[0].role, Role::System);
    msgs[0].content.clone()
}

#[tokio::test]
async fn weather_question_gets_kma_context_but_history_keeps_only_the_question() {
    let (app, llm, kma) = app_with_weather(false).await;
    let user = app.user_of("plain").await;

    let (status, body) = user
        .send(user.post("/chat/voice", json!({"message": "부산 날씨 어때?"})))
        .await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains(r#""weather_ms":"#), "{body}");
    let sys = last_system(&llm);
    assert!(
        sys.starts_with(&format!("{}\n\n[참고 정보: 날씨]", common::base_system())),
        "{sys}"
    );
    assert!(sys.contains("지역 부산"), "{sys}");
    assert!(sys.contains("기온 12.5도"), "{sys}");
    assert_eq!(*kma.grids.lock().unwrap(), vec![Grid { nx: 98, ny: 76 }]);

    // 참고 정보는 저장하지 않는다 (질문과 답만)
    let (_, conv) = user.send(user.get("/conversation")).await;
    assert!(conv.contains("부산 날씨 어때?"), "{conv}");
    assert!(!conv.contains("참고 정보"), "{conv}");

    // 날씨 질문이 아니면 그대로
    user.send(user.post("/chat", json!({"message": "안녕하세요"})))
        .await;
    assert_eq!(last_system(&llm), common::base_system());
    assert_eq!(kma.grids.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn kma_failure_tells_model_not_to_guess() {
    let (app, llm, _) = app_with_weather(true).await;
    let (status, _) = app
        .send(app.post("/chat", json!({"message": "오늘 날씨 어때?"})))
        .await;
    assert_eq!(status, 200);
    let sys = last_system(&llm);
    assert!(sys.contains("가져오지 못했다"), "{sys}");
    assert!(sys.contains("기본 지역인 서울"), "{sys}");
}

#[tokio::test]
async fn admin_sets_default_region() {
    let (app, llm, kma) = app_with_weather(false).await;

    let put = |body: Value| {
        let mut req = app.post("/admin/settings", body);
        *req.method_mut() = Method::PUT;
        req
    };
    let (_, body) = app.send(app.get("/admin/settings")).await;
    let s: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(s["weather"]["enabled"], true);
    assert_eq!(s["weather"]["region"], "서울");
    assert!(
        s["weather"]["regions"]
            .as_array()
            .unwrap()
            .contains(&json!("제주"))
    );

    for bad in [
        json!({"weather_region": "뉴욕"}),
        json!({"weather_region": 3}),
    ] {
        assert_eq!(app.send(put(bad.clone())).await.0, 400, "{bad}");
    }
    let (status, body) = app.send(put(json!({"weather_region": "제주"}))).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["weather"]["region"],
        "제주"
    );
    assert_eq!(
        app.state
            .db
            .app_setting(REGION_KEY)
            .await
            .unwrap()
            .as_deref(),
        Some("제주")
    );

    // 지역 없는 질문은 기본 지역(제주)으로
    app.send(app.post("/chat", json!({"message": "내일 비 와?"})))
        .await;
    assert!(last_system(&llm).contains("기본 지역인 제주"));
    assert_eq!(*kma.grids.lock().unwrap(), vec![Grid { nx: 53, ny: 38 }]);

    // 일반 사용자는 못 바꾼다
    let user = app.user_of("plain").await;
    let mut req = user.post("/admin/settings", json!({"weather_region": "부산"}));
    *req.method_mut() = Method::PUT;
    assert_eq!(user.send(req).await.0, 403);
}
