//! 날씨 정보 (9단계 이후 추가 기능).
//!
//! 질문이 날씨를 묻는 것이면([`is_weather_question`]) 서버가 기상청 공식 자료를 가져와
//! 시스템 프롬프트 뒤에 "참고 정보"로 붙인다. LLM이 직접 검색하지 않으므로 LLM 호출은 그대로 한 번이다.
//!
//! - 밖으로 나가는 것은 지역의 격자 좌표와 시각뿐이다. 사용자 질문은 보내지 않는다.
//! - 지역은 내장 지역표([`regions`])에서 찾고, 없으면 관리자가 정한 기본 지역을 쓴다.
//! - 같은 격자는 [`CACHE_TTL`] 동안 다시 묻지 않는다.
//! - 자료를 못 가져오면 "확인할 수 없다"고 답하도록 알린다 (지어내지 않게).
//! - 서비스 키(`KMA_SERVICE_KEY`)가 없으면 기능이 꺼지고 지금처럼 동작한다.

pub mod kma;
pub mod regions;

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::future::BoxFuture;
use regex::Regex;

use regions::{Grid, Region};

/// 같은 격자의 자료를 다시 쓰는 시간 (실황은 매시, 예보는 3시간마다 바뀜)
pub const CACHE_TTL: Duration = Duration::from_secs(10 * 60);
/// 실패한 격자는 잠시 다시 묻지 않는다 (기상청 장애 때 질문마다 3초씩 기다리지 않도록)
const FAILURE_TTL: Duration = Duration::from_secs(60);
/// `app_settings`에 기본 지역을 저장하는 키
pub const REGION_KEY: &str = "weather_region";

#[derive(Debug, thiserror::Error)]
pub enum WeatherError {
    #[error("날씨 서버 연결 실패: {0}")]
    Http(String),
    #[error("날씨 API 오류: {0}")]
    Api(String),
}

/// 한국 표준시 (UTC+9, 서머타임 없음)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Kst {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    /// 0 = 일요일
    pub weekday: u32,
}

impl Kst {
    /// "2026년 11월 30일 월요일 오전 6시 37분" (답변·프롬프트용 말투)
    pub fn spoken(&self) -> String {
        let (ampm, h12) = match self.hour {
            0 => ("오전", 12),
            h @ 1..=11 => ("오전", h),
            12 => ("오후", 12),
            h => ("오후", h - 12),
        };
        format!(
            "{}년 {}월 {}일 {}요일 {} {}시 {}분",
            self.year,
            self.month,
            self.day,
            WEEKDAYS[self.weekday as usize % 7],
            ampm,
            h12,
            self.minute
        )
    }

    pub fn now() -> Self {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        Self::from_unix(secs)
    }

    pub fn from_unix(secs: i64) -> Self {
        let t = secs + 9 * 3600;
        let days = t.div_euclid(86_400);
        let rem = t.rem_euclid(86_400);
        let (year, month, day) = civil_from_days(days);
        Self {
            year,
            month,
            day,
            hour: (rem / 3600) as u32,
            minute: (rem % 3600 / 60) as u32,
            weekday: (days + 4).rem_euclid(7) as u32, // 1970-01-01은 목요일
        }
    }

    fn to_unix(self) -> i64 {
        days_from_civil(self.year, self.month, self.day) * 86_400
            + (self.hour * 3600 + self.minute * 60) as i64
            - 9 * 3600
    }

    pub fn minus_hours(self, h: u32) -> Self {
        Self::from_unix(self.to_unix() - h as i64 * 3600)
    }

    pub fn plus_days(self, d: i64) -> Self {
        Self::from_unix(self.to_unix() + d * 86_400)
    }

    /// `YYYYMMDD`
    pub fn ymd(&self) -> String {
        format!("{:04}{:02}{:02}", self.year, self.month, self.day)
    }
}

// 그레고리력 날짜 ↔ 1970-01-01부터의 일수 (Howard Hinnant의 알고리즘)
fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y } as i64;
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = m as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y as i32, m, d)
}

/// 지금 날씨 (초단기실황)
#[derive(Debug, Clone, PartialEq)]
pub struct Current {
    /// 관측 시각(시)
    pub hour: u32,
    pub temp: Option<f32>,
    pub humidity: Option<f32>,
    /// 풍속 m/s
    pub wind: Option<f32>,
    /// 1시간 강수량 mm (0이면 None)
    pub rain_1h: Option<f32>,
    /// 강수 형태 (없으면 None)
    pub precip: Option<&'static str>,
}

/// 시간대 하늘 상태
#[derive(Debug, Clone, PartialEq)]
pub struct Sky {
    pub cloud: Option<&'static str>,
    pub precip: Option<&'static str>,
}

/// 하루 예보 요약 (단기예보)
#[derive(Debug, Clone, PartialEq)]
pub struct Day {
    /// `YYYYMMDD`
    pub date: String,
    /// 0 오늘, 1 내일, 2 모레
    pub rel: u8,
    pub tmin: Option<f32>,
    pub tmax: Option<f32>,
    /// 06~12시
    pub am: Option<Sky>,
    /// 12~18시
    pub pm: Option<Sky>,
    /// 18~24시
    pub night: Option<Sky>,
    /// 최고 강수확률 %
    pub pop_max: Option<u8>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Report {
    pub current: Option<Current>,
    pub days: Vec<Day>,
}

/// 날씨 자료 출처. 운영은 [`kma::KmaClient`], 테스트는 가짜.
pub trait WeatherProvider: Send + Sync {
    fn fetch(&self, grid: Grid, now: Kst) -> BoxFuture<'_, Result<Report, WeatherError>>;
}

/// 격자별 마지막 조회 시각과 결과 (실패는 None)
type Cache = HashMap<Grid, (Instant, Option<Arc<Report>>)>;

/// 날씨 기능 (서비스 키가 없으면 provider가 None이고 아무것도 하지 않는다).
pub struct Weather {
    provider: Option<Arc<dyn WeatherProvider>>,
    default_region: RwLock<&'static Region>,
    cache: Mutex<Cache>,
}

impl Weather {
    pub fn new(provider: Option<Arc<dyn WeatherProvider>>) -> Self {
        Self {
            provider,
            default_region: RwLock::new(regions::by_name(regions::DEFAULT_REGION).unwrap()),
            cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn disabled() -> Self {
        Self::new(None)
    }

    pub fn enabled(&self) -> bool {
        self.provider.is_some()
    }

    pub fn default_region(&self) -> &'static Region {
        *self.default_region.read().unwrap()
    }

    /// 기본 지역을 바꾼다. 지역표에 없는 이름이면 false.
    pub fn set_default_region(&self, name: &str) -> bool {
        match regions::by_name(name) {
            Some(r) => {
                *self.default_region.write().unwrap() = r;
                true
            }
            None => false,
        }
    }

    /// 날씨 질문이면 LLM에 붙일 참고 정보를 만든다. 날씨 질문이 아니거나 기능이 꺼져 있으면 None.
    pub async fn context_for(&self, message: &str) -> Option<String> {
        let provider = self.provider.as_ref()?;
        if !is_weather_question(message) {
            return None;
        }
        let asked = regions::find_in(message);
        let region = asked.unwrap_or_else(|| self.default_region());
        let now = Kst::now();
        let report = self.report(provider.as_ref(), region, now).await;
        Some(format_context(
            region,
            asked.is_some(),
            now,
            report.as_deref(),
        ))
    }

    async fn report(
        &self,
        provider: &dyn WeatherProvider,
        region: &Region,
        now: Kst,
    ) -> Option<Arc<Report>> {
        let grid = region.grid();
        if let Some((at, cached)) = self.cache.lock().unwrap().get(&grid) {
            let ttl = if cached.is_some() {
                CACHE_TTL
            } else {
                FAILURE_TTL
            };
            if at.elapsed() < ttl {
                return cached.clone();
            }
        }
        let started = Instant::now();
        let result = match provider.fetch(grid, now).await {
            Ok(r) => {
                tracing::info!(
                    region = region.name,
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "날씨 조회"
                );
                Some(Arc::new(r))
            }
            Err(e) => {
                tracing::warn!(region = region.name, error = %e, "날씨 조회 실패");
                None
            }
        };
        self.cache
            .lock()
            .unwrap()
            .insert(grid, (Instant::now(), result.clone()));
        result
    }
}

fn weather_patterns() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            r"날씨|기온|일기\s*예보|기상|강수|우산|습도|미세\s*먼지|황사|태풍|장마|폭염|한파|",
            r"비(가|는|도)?\s*(와|오|올|온|내리|그치|많이)|",
            r"눈(이|은|도)?\s*(와|오|올|온|내리|쌓)|",
            r"바람(이|은)?\s*(불|세|많이)|",
            r"(오늘|내일|모레|지금|밖|아침|저녁|주말).{0,10}(덥|더워|춥|추워|쌀쌀|따뜻|맑|흐려|흐리|흐릴)"
        ))
        .unwrap()
    })
}

/// 날씨를 묻는 질문인지 (규칙 기반. 작은 LLM에게 판단을 맡기지 않는다)
pub fn is_weather_question(message: &str) -> bool {
    weather_patterns().is_match(message)
}

const WEEKDAYS: [&str; 7] = ["일", "월", "화", "수", "목", "금", "토"];

fn fmt_num(v: f32) -> String {
    let r = (v * 10.0).round() / 10.0;
    if r.fract() == 0.0 {
        format!("{}", r as i64)
    } else {
        format!("{r:.1}")
    }
}

/// 기온. 영하는 "영하 N도"로 쓴다 ("-2도"는 모델·TTS 모두 잘못 읽기 쉬움).
fn temp(v: f32) -> String {
    if v < 0.0 && fmt_num(-v) != "0" {
        format!("영하 {}도", fmt_num(-v))
    } else {
        format!("{}도", fmt_num(v.abs())) // 0 또는 반올림하면 0이 되는 영하
    }
}

fn sky_text(s: &Sky) -> String {
    match (s.cloud, s.precip) {
        (Some(c), Some(p)) => format!("{c}, {p}"),
        (Some(c), None) => c.to_string(),
        (None, Some(p)) => p.to_string(),
        (None, None) => String::new(),
    }
}

/// LLM에 붙일 참고 정보. 숫자는 아라비아 숫자로 둔다 (TTS 전처리가 읽음).
pub fn format_context(region: &Region, asked: bool, now: Kst, report: Option<&Report>) -> String {
    let mut s = String::new();
    let _ = write!(
        s,
        "[참고 정보: 날씨] 지금은 {}년 {}월 {}일 {}요일 {}시 {}분이다. ",
        now.year,
        now.month,
        now.day,
        WEEKDAYS[now.weekday as usize % 7],
        now.hour,
        now.minute
    );
    if !asked {
        let _ = write!(
            s,
            "질문에 지역이 없거나 알 수 없는 지역이라 기본 지역인 {}의 날씨다. \
             질문한 지역이 {}가 아니면 그 지역 날씨는 확인할 수 없다고 말하라. ",
            region.name, region.name
        );
    }
    let Some(r) = report.filter(|r| r.current.is_some() || !r.days.is_empty()) else {
        let _ = write!(
            s,
            "기상청 날씨 정보를 지금 가져오지 못했다. 날씨를 추측하지 말고, 지금은 날씨 정보를 확인할 수 없다고 짧게 말하라."
        );
        return s;
    };
    let _ = write!(s, "기상청 자료, 지역 {}. ", region.name);
    if let Some(c) = &r.current {
        let mut parts = Vec::new();
        if let Some(t) = c.temp {
            parts.push(format!("기온 {}", temp(t)));
        }
        match (c.precip, c.rain_1h) {
            (Some(p), Some(mm)) => parts.push(format!("{p}, 1시간 강수량 {}mm", fmt_num(mm))),
            (Some(p), None) => parts.push(p.to_string()),
            _ => parts.push("강수 없음".into()),
        }
        if let Some(h) = c.humidity {
            parts.push(format!("습도 {}%", fmt_num(h)));
        }
        if let Some(w) = c.wind {
            parts.push(format!("바람 초속 {}m", fmt_num(w)));
        }
        let _ = write!(s, "{}시 관측: {}. ", c.hour, parts.join(", "));
    }
    for d in &r.days {
        let label = ["오늘", "내일", "모레"][d.rel.min(2) as usize];
        let mut parts = Vec::new();
        match (d.tmin, d.tmax) {
            (Some(a), Some(b)) if d.rel == 0 => {
                parts.push(format!("남은 시간 기온 {}에서 {}", temp(a), temp(b)))
            }
            (Some(a), Some(b)) => parts.push(format!("최저 {}, 최고 {}", temp(a), temp(b))),
            _ => {}
        }
        for (name, sky) in [("오전", &d.am), ("오후", &d.pm), ("밤", &d.night)] {
            if let Some(sky) = sky {
                let t = sky_text(sky);
                if !t.is_empty() {
                    parts.push(format!("{name} {t}"));
                }
            }
        }
        if let Some(p) = d.pop_max {
            parts.push(format!("강수확률 최고 {p}%"));
        }
        if !parts.is_empty() {
            let _ = write!(s, "{label} 예보: {}. ", parts.join(", "));
        }
    }
    s.push_str(
        "이 자료에 있는 내용만 말하고, 없는 내용(미세먼지, 다른 날짜 등)은 확인할 수 없다고 말하라. \
         질문에 필요한 것만 골라 짧게 답하라.",
    );
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kst_conversion() {
        // 2026-11-29 16:45 KST = 07:45 UTC
        let t = Kst::from_unix(1_795_938_300);
        assert_eq!(
            (t.year, t.month, t.day, t.hour, t.minute),
            (2026, 11, 29, 16, 45)
        );
        assert_eq!(t.weekday, 0); // 일요일
        assert_eq!(t.plus_days(3).ymd(), "20261202");
        assert_eq!(t.minus_hours(17).ymd(), "20261128");
        let ny = Kst::from_unix(1_798_729_200); // 2027-01-01 00:00 KST
        assert_eq!((ny.year, ny.month, ny.day, ny.hour), (2027, 1, 1, 0));
        assert_eq!(ny.weekday, 5); // 금요일
    }

    #[test]
    fn detects_weather_questions() {
        let yes = [
            "오늘 날씨 어때?",
            "내일 비 와?",
            "주말에 비가 올까요",
            "우산 챙겨야 해?",
            "지금 밖에 추워?",
            "내일 아침 쌀쌀해?",
            "부산 기온 알려줘",
            "눈이 와?",
            "오늘 미세먼지 어때?",
            "바람 많이 불어?",
        ];
        let no = [
            "안녕하세요",
            "비밀번호를 잊어버렸어요",
            "비용이 얼마예요?",
            "눈이 아파요",
            "회의 일정 알려줘",
            "오늘 저녁 메뉴 추천해줘",
        ];
        for q in yes {
            assert!(is_weather_question(q), "{q}");
        }
        for q in no {
            assert!(!is_weather_question(q), "{q}");
        }
    }

    fn now() -> Kst {
        Kst {
            year: 2026,
            month: 11,
            day: 29,
            hour: 16,
            minute: 45,
            weekday: 0,
        }
    }

    #[test]
    fn spoken_time() {
        let t = Kst::from_unix(1_795_938_300); // 2026-11-29 16:45 일
        assert_eq!(t.spoken(), "2026년 11월 29일 일요일 오후 4시 45분");
        assert_eq!(
            t.minus_hours(16).spoken(),
            "2026년 11월 29일 일요일 오전 12시 45분"
        );
    }

    #[test]
    fn temperature_wording() {
        assert_eq!(temp(-2.0), "영하 2도");
        assert_eq!(temp(-0.04), "0도");
        assert_eq!(temp(12.5), "12.5도");
        assert_eq!(temp(0.0), "0도");
    }

    #[test]
    fn context_text() {
        let seoul = regions::by_name("서울").unwrap();
        let report = Report {
            current: Some(Current {
                hour: 16,
                temp: Some(7.3),
                humidity: Some(60.0),
                wind: Some(2.0),
                rain_1h: None,
                precip: None,
            }),
            days: vec![Day {
                date: "20261130".into(),
                rel: 1,
                tmin: Some(-2.0),
                tmax: Some(9.5),
                am: Some(Sky {
                    cloud: Some("맑음"),
                    precip: None,
                }),
                pm: Some(Sky {
                    cloud: Some("흐림"),
                    precip: Some("비"),
                }),
                night: None,
                pop_max: Some(60),
            }],
        };
        let s = format_context(seoul, true, now(), Some(&report));
        assert!(s.contains("2026년 11월 29일 일요일 16시 45분"), "{s}");
        assert!(
            s.contains("16시 관측: 기온 7.3도, 강수 없음, 습도 60%, 바람 초속 2m."),
            "{s}"
        );
        assert!(
            s.contains(
                "내일 예보: 최저 영하 2도, 최고 9.5도, 오전 맑음, 오후 흐림, 비, 강수확률 최고 60%."
            ),
            "{s}"
        );
        assert!(!s.contains("기본 지역"), "{s}");

        let s = format_context(seoul, false, now(), Some(&report));
        assert!(s.contains("기본 지역인 서울"), "{s}");

        let s = format_context(seoul, true, now(), None);
        assert!(s.contains("확인할 수 없다"), "{s}");
        assert!(!s.contains("관측"), "{s}");
    }

    struct Counting(std::sync::atomic::AtomicUsize, bool);
    impl WeatherProvider for Counting {
        fn fetch(&self, _: Grid, _: Kst) -> BoxFuture<'_, Result<Report, WeatherError>> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let ok = self.1;
            Box::pin(async move {
                if ok {
                    Ok(Report::default())
                } else {
                    Err(WeatherError::Http("down".into()))
                }
            })
        }
    }

    #[tokio::test]
    async fn caches_per_grid_and_skips_non_weather() {
        let p = Arc::new(Counting(Default::default(), true));
        let w = Weather::new(Some(p.clone()));
        assert!(w.context_for("안녕").await.is_none());
        w.context_for("서울 날씨").await.unwrap();
        w.context_for("오늘 날씨 어때?").await.unwrap(); // 기본 지역 = 서울, 캐시 사용
        assert_eq!(p.0.load(std::sync::atomic::Ordering::SeqCst), 1);
        w.context_for("부산 날씨").await.unwrap();
        assert_eq!(p.0.load(std::sync::atomic::Ordering::SeqCst), 2);

        assert!(w.set_default_region("부산"));
        assert!(!w.set_default_region("뉴욕"));
        assert_eq!(w.default_region().name, "부산");
    }

    #[tokio::test]
    async fn failure_is_reported_and_briefly_cached() {
        let p = Arc::new(Counting(Default::default(), false));
        let w = Weather::new(Some(p.clone()));
        let s = w.context_for("서울 날씨").await.unwrap();
        assert!(s.contains("가져오지 못했다"), "{s}");
        w.context_for("서울 날씨").await.unwrap();
        assert_eq!(p.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn disabled_does_nothing() {
        assert!(Weather::disabled().context_for("오늘 날씨").await.is_none());
    }
}
