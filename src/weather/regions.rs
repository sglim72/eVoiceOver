//! 날씨 지역표: 질문에 나온 지역 이름 → 기상청 격자 좌표.
//!
//! 지역 이름은 서버에 내장한 표로만 찾는다 (외부 지오코딩 호출 없음).
//! 좌표는 시청·군청 부근 위경도이며, 기상청 격자(5 km)로 바꿔 쓴다.

/// 기상청 단기예보 격자 좌표
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Grid {
    pub nx: i32,
    pub ny: i32,
}

#[derive(Debug)]
pub struct Region {
    /// 화면·답변에 쓰는 이름
    pub name: &'static str,
    /// 질문에서 찾을 이름들 (`name` 포함)
    pub aliases: &'static [&'static str],
    pub lat: f64,
    pub lon: f64,
}

impl Region {
    pub fn grid(&self) -> Grid {
        to_grid(self.lat, self.lon)
    }
}

macro_rules! regions {
    ($( $name:literal $( | $alias:literal )* => $lat:literal, $lon:literal; )*) => {
        &[ $( Region { name: $name, aliases: &[$name $(, $alias)*], lat: $lat, lon: $lon }, )* ]
    };
}

/// 도 이름은 도청 소재지 날씨로 답한다.
pub static REGIONS: &[Region] = regions! {
    "서울" => 37.5665, 126.9780;
    "부산" => 35.1796, 129.0756;
    "대구" => 35.8714, 128.6014;
    "인천" => 37.4563, 126.7052;
    "광주" => 35.1595, 126.8526;
    "대전" => 36.3504, 127.3845;
    "울산" => 35.5384, 129.3114;
    "세종" => 36.4800, 127.2890;
    "수원" | "경기도" | "경기" => 37.2636, 127.0286;
    "성남" | "분당" | "판교" => 37.4200, 127.1267;
    "고양" | "일산" => 37.6584, 126.8320;
    "용인" => 37.2411, 127.1776;
    "부천" => 37.5034, 126.7660;
    "안산" => 37.3219, 126.8309;
    "안양" => 37.3943, 126.9568;
    "남양주" => 37.6360, 127.2165;
    "화성" | "동탄" => 37.1995, 126.8312;
    "평택" => 36.9921, 127.1129;
    "의정부" => 37.7381, 127.0337;
    "파주" => 37.7599, 126.7800;
    "김포" => 37.6153, 126.7156;
    "시흥" => 37.3800, 126.8029;
    "광명" => 37.4786, 126.8646;
    "하남" => 37.5393, 127.2149;
    "이천" => 37.2723, 127.4350;
    "춘천" | "강원도" | "강원" => 37.8813, 127.7298;
    "원주" => 37.3422, 127.9202;
    "강릉" => 37.7519, 128.8761;
    "속초" => 38.2070, 128.5918;
    "동해시" => 37.5247, 129.1143;
    "청주" | "충청북도" | "충북" => 36.6424, 127.4890;
    "충주" => 36.9910, 127.9260;
    "천안" => 36.8151, 127.1139;
    "아산" => 36.7898, 127.0019;
    "서산" => 36.7848, 126.4503;
    "홍성" | "충청남도" | "충남" => 36.6011, 126.6608;
    "전주" | "전라북도" | "전북" => 35.8242, 127.1480;
    "군산" => 35.9676, 126.7369;
    "익산" => 35.9483, 126.9577;
    "목포" => 34.8118, 126.3922;
    "여수" => 34.7604, 127.6622;
    "순천" => 34.9506, 127.4872;
    "무안" | "전라남도" | "전남" => 34.9904, 126.4817;
    "포항" => 36.0190, 129.3435;
    "경주" => 35.8562, 129.2247;
    "안동" | "경상북도" | "경북" => 36.5684, 128.7294;
    "구미시" => 36.1195, 128.3446;
    "창원" | "경상남도" | "경남" | "마산" => 35.2280, 128.6811;
    "진주" => 35.1800, 128.1076;
    "김해" => 35.2285, 128.8894;
    "양산" => 35.3350, 129.0373;
    "거제" => 34.8806, 128.6211;
    "통영" => 34.8544, 128.4331;
    "제주" => 33.4996, 126.5312;
    "서귀포" => 33.2541, 126.5600;
    "울릉" => 37.4844, 130.9058;
};

/// 처음 쓰는 기본 지역 (관리자가 `/admin`에서 바꾼다)
pub const DEFAULT_REGION: &str = "서울";

pub fn by_name(name: &str) -> Option<&'static Region> {
    REGIONS.iter().find(|r| r.name == name)
}

/// 질문에 나온 지역. 여러 개면 가장 앞에 나온 것, 같은 위치면 더 긴 이름.
pub fn find_in(text: &str) -> Option<&'static Region> {
    let mut best: Option<(usize, usize, &'static Region)> = None;
    for r in REGIONS {
        for alias in r.aliases {
            if let Some(pos) = text.find(alias) {
                let better = match best {
                    None => true,
                    Some((p, len, _)) => pos < p || (pos == p && alias.len() > len),
                };
                if better {
                    best = Some((pos, alias.len(), r));
                }
            }
        }
    }
    best.map(|(_, _, r)| r)
}

/// 위경도 → 기상청 격자 (기상청 단기예보 API 활용가이드의 Lambert 정각원추도법 변환).
pub fn to_grid(lat: f64, lon: f64) -> Grid {
    use std::f64::consts::PI;
    const RE: f64 = 6371.00877; // 지구 반경 (km)
    const GRID: f64 = 5.0; // 격자 간격 (km)
    const SLAT1: f64 = 30.0;
    const SLAT2: f64 = 60.0;
    const OLON: f64 = 126.0;
    const OLAT: f64 = 38.0;
    const XO: f64 = 43.0;
    const YO: f64 = 136.0;
    let deg = PI / 180.0;
    let re = RE / GRID;
    let (slat1, slat2, olon, olat) = (SLAT1 * deg, SLAT2 * deg, OLON * deg, OLAT * deg);
    let sn = ((slat1.cos() / slat2.cos()).ln())
        / ((PI * 0.25 + slat2 * 0.5).tan() / (PI * 0.25 + slat1 * 0.5).tan()).ln();
    let sf = (PI * 0.25 + slat1 * 0.5).tan().powf(sn) * slat1.cos() / sn;
    let ro = re * sf / (PI * 0.25 + olat * 0.5).tan().powf(sn);
    let ra = re * sf / (PI * 0.25 + lat * deg * 0.5).tan().powf(sn);
    let mut theta = lon * deg - olon;
    if theta > PI {
        theta -= 2.0 * PI;
    }
    if theta < -PI {
        theta += 2.0 * PI;
    }
    theta *= sn;
    Grid {
        nx: (ra * theta.sin() + XO + 0.5).floor() as i32,
        ny: (ro - ra * theta.cos() + YO + 0.5).floor() as i32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_matches_kma_reference_points() {
        // 기상청 격자 목록의 대표 지점
        assert_eq!(by_name("서울").unwrap().grid(), Grid { nx: 60, ny: 127 });
        assert_eq!(by_name("부산").unwrap().grid(), Grid { nx: 98, ny: 76 });
        assert_eq!(by_name("제주").unwrap().grid(), Grid { nx: 53, ny: 38 });
        assert_eq!(by_name("대전").unwrap().grid(), Grid { nx: 67, ny: 100 });
    }

    #[test]
    fn every_region_is_inside_kma_grid() {
        // 단기예보 격자 범위: nx 1~149, ny 1~253
        for r in REGIONS {
            let g = r.grid();
            assert!(
                (1..=149).contains(&g.nx) && (1..=253).contains(&g.ny),
                "{}",
                r.name
            );
        }
    }

    #[test]
    fn names_are_unique() {
        let mut all: Vec<&str> = REGIONS
            .iter()
            .flat_map(|r| r.aliases.iter().copied())
            .collect();
        all.sort();
        let n = all.len();
        all.dedup();
        assert_eq!(all.len(), n);
        assert!(by_name(DEFAULT_REGION).is_some());
    }

    #[test]
    fn finds_region_in_question() {
        let cases = [
            ("오늘 부산 날씨 어때?", Some("부산")),
            ("서울특별시 내일 비 와?", Some("서울")),
            ("제주도는 바람 많이 불어?", Some("제주")),
            ("서귀포 날씨", Some("서귀포")),
            ("경기도 날씨 알려줘", Some("수원")),
            ("분당은 추워?", Some("성남")),
            ("대구랑 부산 중에 어디가 더워?", Some("대구")),
            ("오늘 날씨 어때?", None),
            ("뉴욕 날씨는?", None),
        ];
        for (q, want) in cases {
            assert_eq!(find_in(q).map(|r| r.name), want, "{q}");
        }
    }
}
