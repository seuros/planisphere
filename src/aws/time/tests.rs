//! Tests for [`time`](super).

use super::*;

#[test]
fn formats_and_parses_utc() {
    let t = UNIX_EPOCH + Duration::from_hours(380_376); // 2013-05-24T00:00:00Z
    assert_eq!(amz_date(t), "20130524T000000Z");
    assert_eq!(parse_rfc3339("2013-05-24T00:00:00Z"), Some(t));
    let leap = parse_rfc3339("2024-02-29T23:59:59.123Z").expect("leap day");
    assert_eq!(amz_date(leap), "20240229T235959Z");
    assert_eq!(parse_rfc3339("not a date"), None);
}
