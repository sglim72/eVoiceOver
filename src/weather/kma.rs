//! 기상청 단기예보 조회서비스 (공공데이터포털 `VilageFcstInfoService_2.0`).
//!
//! - 초단기실황(`getUltraSrtNcst`): 매시 정시 관측, 지금 날씨.
//! - 단기예보(`getVilageFcst`): 하루 8번(02·05·…·23시) 발표, 오늘~모레 시간별 예보.
//!
//! 서비스 키(`KMA_SERVICE_KEY`)는 URL 쿼리로 가므로, reqwest 오류를 로그에 남길 때 반드시
//! `without_url()`로 URL을 지운다. 요청에 담기는 것은 격자 좌표와 시각뿐이다 (사용자 질문은 보내지 않는다).

use std::time::Duration;

use futures_util::future::BoxFuture;
use serde::Deserialize;

use super::regions::Grid;
use super::{Current, Day, Kst, Report, Sky, WeatherError, WeatherProvider};
use crate::auth::Secret;

pub const BASE_URL: &str = "https://apis.data.go.kr/1360000/VilageFcstInfoService_2.0";

pub struct KmaClient {
    http: reqwest::Client,
    base_url: String,
    /// 디코딩된 서비스 키 (reqwest가 쿼리에 넣을 때 인코딩한다)
    key: Secret,
}

impl KmaClient {
    pub fn new(key: &Secret, base_url: &str) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(3))
            .connect_timeout(Duration::from_secs(2))
            .build()?;
        Ok(Self {
            http,
            base_url: base_url.trim_end_matches('/').to_string(),
            key: Secret(percent_decode(key.0.trim())),
        })
    }

    async fn items(
        &self,
        op: &str,
        grid: Grid,
        base: (String, String),
    ) -> Result<Vec<Item>, WeatherError> {
        let nx = grid.nx.to_string();
        let ny = grid.ny.to_string();
        let resp = self
            .http
            .get(format!("{}/{op}", self.base_url))
            .query(&[
                ("serviceKey", self.key.0.as_str()),
                ("pageNo", "1"),
                ("numOfRows", "1000"),
                ("dataType", "JSON"),
                ("base_date", &base.0),
                ("base_time", &base.1),
                ("nx", &nx),
                ("ny", &ny),
            ])
            .send()
            .await
            .map_err(|e| WeatherError::Http(e.without_url().to_string()))?;
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| WeatherError::Http(e.without_url().to_string()))?;
        // 키 오류 등은 4xx와 함께 오류 본문이 오므로 본문의 사유를 먼저 본다.
        match parse_items(&body) {
            Err(WeatherError::Api(m)) if !status.is_success() => {
                Err(WeatherError::Api(format!("HTTP {status}: {m}")))
            }
            other => other,
        }
    }
}

impl WeatherProvider for KmaClient {
    fn fetch(&self, grid: Grid, now: Kst) -> BoxFuture<'_, Result<Report, WeatherError>> {
        Box::pin(async move {
            let (ncst, fcst) = futures_util::join!(
                self.items("getUltraSrtNcst", grid, ncst_base(now)),
                self.items("getVilageFcst", grid, fcst_base(now)),
            );
            // 둘 중 하나만 성공해도 아는 만큼 답한다.
            match (ncst, fcst) {
                (Err(e), Err(_)) => Err(e),
                (n, f) => Ok(Report {
                    current: n.ok().and_then(|items| current_from(&items)),
                    days: f.map(|items| days_from(&items, now)).unwrap_or_default(),
                }),
            }
        })
    }
}

/// 응답 항목. 실황은 `obsrValue`, 예보는 `fcstDate`·`fcstTime`·`fcstValue`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    #[serde(default)]
    pub base_date: String,
    #[serde(default)]
    pub base_time: String,
    pub category: String,
    #[serde(default)]
    pub obsr_value: Option<String>,
    #[serde(default)]
    pub fcst_date: Option<String>,
    #[serde(default)]
    pub fcst_time: Option<String>,
    #[serde(default)]
    pub fcst_value: Option<String>,
}

#[derive(Deserialize)]
struct Envelope {
    response: Response,
}
#[derive(Deserialize)]
struct Response {
    header: Header,
    body: Option<Body>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Header {
    result_code: String,
    result_msg: String,
}
#[derive(Deserialize)]
struct Body {
    items: Items,
}
#[derive(Deserialize)]
struct Items {
    item: Vec<Item>,
}

/// 응답 본문 해석. 키 오류 등은 JSON 대신 XML(`<returnAuthMsg>`)로 오기도 한다.
pub fn parse_items(body: &str) -> Result<Vec<Item>, WeatherError> {
    let trimmed = body.trim_start();
    if trimmed.starts_with('<') {
        let msg = xml_tag(trimmed, "returnAuthMsg")
            .or_else(|| xml_tag(trimmed, "resultMsg"))
            .or_else(|| xml_tag(trimmed, "errMsg"))
            .unwrap_or("알 수 없는 XML 응답");
        return Err(WeatherError::Api(msg.to_string()));
    }
    let value: serde_json::Value = serde_json::from_str(body)
        .map_err(|e| WeatherError::Api(format!("응답 형식 오류: {e}")))?;
    // 게이트웨이 오류: {"OpenAPI_ServiceResponse":{"cmmMsgHeader":{"errMsg":..,"returnAuthMsg":..}}}
    if let Some(h) = value.pointer("/OpenAPI_ServiceResponse/cmmMsgHeader") {
        let pick = |k: &str| h.get(k).and_then(|v| v.as_str()).unwrap_or("");
        return Err(WeatherError::Api(
            format!("{} {}", pick("errMsg"), pick("returnAuthMsg"))
                .trim()
                .to_string(),
        ));
    }
    let env: Envelope = serde_json::from_value(value)
        .map_err(|e| WeatherError::Api(format!("응답 형식 오류: {e}")))?;
    let h = env.response.header;
    if h.result_code != "00" {
        return Err(WeatherError::Api(format!(
            "{} {}",
            h.result_code, h.result_msg
        )));
    }
    env.response
        .body
        .map(|b| b.items.item)
        .ok_or_else(|| WeatherError::Api("빈 응답".into()))
}

fn xml_tag<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find("</")? + start;
    Some(xml[start..end].trim())
}

/// 초단기실황 발표 시각: 정시 자료가 40분쯤 뒤에 확실히 나오므로 그 전에는 한 시간 앞 자료.
pub fn ncst_base(now: Kst) -> (String, String) {
    let t = if now.minute < 40 {
        now.minus_hours(1)
    } else {
        now
    };
    (t.ymd(), format!("{:02}00", t.hour))
}

/// 단기예보 발표 시각: 02·05·08·11·14·17·20·23시, 발표 10분 뒤부터 조회. 02:10 전이면 전날 23시.
pub fn fcst_base(now: Kst) -> (String, String) {
    let mins = now.hour * 60 + now.minute;
    let base = [23u32, 20, 17, 14, 11, 8, 5, 2]
        .into_iter()
        .find(|h| mins >= h * 60 + 10);
    match base {
        Some(h) => (now.ymd(), format!("{h:02}00")),
        None => (now.minus_hours(now.hour + 1).ymd(), "2300".into()),
    }
}

fn num(v: &Option<String>) -> Option<f32> {
    v.as_deref()?.trim().parse().ok()
}

fn current_from(items: &[Item]) -> Option<Current> {
    let get = |c: &str| items.iter().find(|i| i.category == c);
    let temp = get("T1H").and_then(|i| num(&i.obsr_value));
    let base = items.first()?;
    let hour = base.base_time.get(..2)?.parse().ok()?;
    Some(Current {
        hour,
        temp,
        humidity: get("REH").and_then(|i| num(&i.obsr_value)),
        wind: get("WSD").and_then(|i| num(&i.obsr_value)),
        rain_1h: get("RN1")
            .and_then(|i| num(&i.obsr_value))
            .filter(|v| *v > 0.0),
        precip: get("PTY")
            .and_then(|i| num(&i.obsr_value))
            .and_then(|v| precip_ncst(v as i32)),
    })
}

/// 초단기실황 강수형태: 0 없음, 1 비, 2 비/눈, 3 눈, 5 빗방울, 6 빗방울눈날림, 7 눈날림
fn precip_ncst(code: i32) -> Option<&'static str> {
    match code {
        1 => Some("비"),
        2 => Some("비 또는 눈"),
        3 => Some("눈"),
        5 => Some("빗방울"),
        6 => Some("빗방울과 눈날림"),
        7 => Some("눈날림"),
        _ => None,
    }
}

/// 단기예보 강수형태: 0 없음, 1 비, 2 비/눈, 3 눈, 4 소나기
fn precip_fcst(code: i32) -> Option<&'static str> {
    match code {
        1 => Some("비"),
        2 => Some("비 또는 눈"),
        3 => Some("눈"),
        4 => Some("소나기"),
        _ => None,
    }
}

/// 예보 항목 → 오늘(지금 이후)·내일·모레 요약
fn days_from(items: &[Item], now: Kst) -> Vec<Day> {
    let today = now.ymd();
    let now_hm = format!("{:02}00", now.hour);
    let mut dates: Vec<&str> = items
        .iter()
        .filter_map(|i| i.fcst_date.as_deref())
        .collect();
    dates.sort();
    dates.dedup();
    let mut days = Vec::new();
    for date in dates {
        // 오늘=0, 내일=1, 모레=2. 그 밖의 날짜는 버린다.
        let Some(rel) = (0..3u8).find(|n| now.plus_days(*n as i64).ymd() == date) else {
            continue;
        };
        let of_day: Vec<&Item> = items
            .iter()
            .filter(|i| i.fcst_date.as_deref() == Some(date))
            .filter(|i| date != today || i.fcst_time.as_deref().unwrap_or("") >= now_hm.as_str())
            .collect();
        if of_day.is_empty() {
            continue;
        }
        let vals = |c: &str| -> Vec<(u32, f32)> {
            of_day
                .iter()
                .filter(|i| i.category == c)
                .filter_map(|i| {
                    let h = i.fcst_time.as_deref()?.get(..2)?.parse().ok()?;
                    Some((h, num(&i.fcst_value)?))
                })
                .collect()
        };
        let tmp = vals("TMP");
        let min_of = |v: &[(u32, f32)]| v.iter().map(|x| x.1).reduce(f32::min);
        let max_of = |v: &[(u32, f32)]| v.iter().map(|x| x.1).reduce(f32::max);
        let tmin = min_of(&vals("TMN")).or_else(|| min_of(&tmp));
        let tmax = max_of(&vals("TMX")).or_else(|| max_of(&tmp));
        let sky = vals("SKY");
        let pty = vals("PTY");
        let half = |from: u32, to: u32| -> Option<Sky> {
            let in_range = |h: &u32| (from..to).contains(h);
            let precip = pty
                .iter()
                .filter(|(h, _)| in_range(h))
                .filter_map(|(_, v)| precip_fcst(*v as i32))
                .next();
            let skies: Vec<f32> = sky
                .iter()
                .filter(|(h, _)| in_range(h))
                .map(|x| x.1)
                .collect();
            if skies.is_empty() && precip.is_none() {
                return None;
            }
            Some(Sky {
                // 구간에서 가장 흐린 하늘 (1 맑음, 3 구름많음, 4 흐림)
                cloud: skies.into_iter().reduce(f32::max).map(|v| match v as i32 {
                    1 => "맑음",
                    3 => "구름 많음",
                    _ => "흐림",
                }),
                precip,
            })
        };
        days.push(Day {
            date: date.to_string(),
            rel,
            tmin,
            tmax,
            am: half(6, 12),
            pm: half(12, 18),
            night: half(18, 24),
            pop_max: max_of(&vals("POP")).map(|v| v as u8),
        });
    }
    days
}

/// `%`가 들어 있으면 이미 인코딩된 키(포털의 "Encoding" 키)로 보고 디코딩한다.
fn percent_decode(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Some(b) = std::str::from_utf8(&bytes[i + 1..i + 3])
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kst(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> Kst {
        Kst {
            year: y,
            month: mo,
            day: d,
            hour: h,
            minute: mi,
            weekday: 0,
        }
    }

    #[test]
    fn base_times() {
        assert_eq!(
            ncst_base(kst(2026, 11, 29, 16, 45)),
            ("20261129".into(), "1600".into())
        );
        assert_eq!(
            ncst_base(kst(2026, 11, 29, 16, 5)),
            ("20261129".into(), "1500".into())
        );
        assert_eq!(
            ncst_base(kst(2026, 12, 1, 0, 10)),
            ("20261130".into(), "2300".into())
        );
        assert_eq!(
            fcst_base(kst(2026, 11, 29, 16, 45)),
            ("20261129".into(), "1400".into())
        );
        assert_eq!(
            fcst_base(kst(2026, 11, 29, 17, 10)),
            ("20261129".into(), "1700".into())
        );
        assert_eq!(
            fcst_base(kst(2026, 11, 29, 17, 9)),
            ("20261129".into(), "1400".into())
        );
        assert_eq!(
            fcst_base(kst(2026, 11, 29, 2, 9)),
            ("20261128".into(), "2300".into())
        );
        assert_eq!(
            fcst_base(kst(2027, 1, 1, 1, 0)),
            ("20261231".into(), "2300".into())
        );
    }

    #[test]
    fn decodes_encoded_key() {
        assert_eq!(percent_decode("ab%2Bc%3D%3D"), "ab+c==");
        assert_eq!(percent_decode("plain+key=="), "plain+key==");
    }

    #[test]
    fn xml_error_is_reported_without_key() {
        let xml = "<OpenAPI_ServiceResponse><cmmMsgHeader><errMsg>SERVICE ERROR</errMsg>\
            <returnAuthMsg>SERVICE_KEY_IS_NOT_REGISTERED_ERROR</returnAuthMsg>\
            <returnReasonCode>30</returnReasonCode></cmmMsgHeader></OpenAPI_ServiceResponse>";
        match parse_items(xml) {
            Err(WeatherError::Api(m)) => assert_eq!(m, "SERVICE_KEY_IS_NOT_REGISTERED_ERROR"),
            other => panic!("{other:?}"),
        }
        let gw = r#"{"OpenAPI_ServiceResponse":{"cmmMsgHeader":{"errMsg":"SERVICE_KEY_IS_NULL","returnAuthMsg":"서비스 접근거부","returnReasonCode":"20"}}}"#;
        assert!(
            matches!(parse_items(gw), Err(WeatherError::Api(m)) if m == "SERVICE_KEY_IS_NULL 서비스 접근거부")
        );
        let no_data = r#"{"response":{"header":{"resultCode":"03","resultMsg":"NO_DATA"}}}"#;
        assert!(matches!(parse_items(no_data), Err(WeatherError::Api(m)) if m.contains("NO_DATA")));
    }

    #[test]
    fn parses_current_observation() {
        let body = r#"{"response":{"header":{"resultCode":"00","resultMsg":"NORMAL_SERVICE"},
          "body":{"dataType":"JSON","items":{"item":[
            {"baseDate":"20261129","baseTime":"1600","category":"PTY","nx":60,"ny":127,"obsrValue":"1"},
            {"baseDate":"20261129","baseTime":"1600","category":"REH","nx":60,"ny":127,"obsrValue":"85"},
            {"baseDate":"20261129","baseTime":"1600","category":"RN1","nx":60,"ny":127,"obsrValue":"0.5"},
            {"baseDate":"20261129","baseTime":"1600","category":"T1H","nx":60,"ny":127,"obsrValue":"7.3"},
            {"baseDate":"20261129","baseTime":"1600","category":"WSD","nx":60,"ny":127,"obsrValue":"2.1"}
          ]},"pageNo":1,"numOfRows":1000,"totalCount":5}}}"#;
        let c = current_from(&parse_items(body).unwrap()).unwrap();
        assert_eq!(c.hour, 16);
        assert_eq!(c.temp, Some(7.3));
        assert_eq!(c.humidity, Some(85.0));
        assert_eq!(c.precip, Some("비"));
        assert_eq!(c.rain_1h, Some(0.5));
        assert_eq!(c.wind, Some(2.1));
    }

    fn fc(date: &str, time: &str, cat: &str, v: &str) -> Item {
        Item {
            base_date: "20261129".into(),
            base_time: "1400".into(),
            category: cat.into(),
            obsr_value: None,
            fcst_date: Some(date.into()),
            fcst_time: Some(time.into()),
            fcst_value: Some(v.into()),
        }
    }

    #[test]
    fn summarizes_forecast_days() {
        let items = vec![
            // 오늘: 지난 시각(1300)은 빼고 1600 이후만
            fc("20261129", "1300", "TMP", "20"),
            fc("20261129", "1600", "TMP", "12"),
            fc("20261129", "2100", "TMP", "8"),
            fc("20261129", "1600", "SKY", "1"),
            fc("20261129", "2100", "SKY", "3"),
            fc("20261129", "1600", "PTY", "0"),
            fc("20261129", "2100", "PTY", "0"),
            fc("20261129", "1600", "POP", "10"),
            fc("20261129", "2100", "POP", "20"),
            // 내일: TMN/TMX가 있으면 우선
            fc("20261130", "0600", "TMN", "2"),
            fc("20261130", "1500", "TMX", "11"),
            fc("20261130", "0900", "TMP", "4"),
            fc("20261130", "0900", "SKY", "4"),
            fc("20261130", "0900", "PTY", "1"),
            fc("20261130", "1500", "SKY", "3"),
            fc("20261130", "1500", "PTY", "0"),
            fc("20261130", "0900", "POP", "70"),
            fc("20261201", "0900", "TMP", "1"),
        ];
        let days = days_from(&items, kst(2026, 11, 29, 16, 45));
        assert_eq!(days.len(), 3);
        let t = &days[0];
        assert_eq!(
            (t.rel, t.tmin, t.tmax, t.pop_max),
            (0, Some(8.0), Some(12.0), Some(20))
        );
        assert_eq!(t.pm.as_ref().unwrap().cloud, Some("맑음"));
        assert_eq!(t.night.as_ref().unwrap().cloud, Some("구름 많음"));
        assert!(t.am.is_none());
        let m = &days[1];
        assert_eq!(
            (m.rel, m.tmin, m.tmax, m.pop_max),
            (1, Some(2.0), Some(11.0), Some(70))
        );
        let am = m.am.as_ref().unwrap();
        assert_eq!((am.cloud, am.precip), (Some("흐림"), Some("비")));
        assert_eq!(days[2].rel, 2);
    }
}
