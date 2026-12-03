//! Public malformed-input regressions; no wallet files, credentials or network.
use oracle_node::fifty::{parse_decimal, validate_decimal};

#[test]
fn malformed_decimal_inputs_are_rejected_without_panics() {
    let mut invalid = vec![
        "".to_owned(),
        " ".into(),
        " 1".into(),
        "1 ".into(),
        "1\n".into(),
        "\n1".into(),
        "1\r\n".into(),
        "\t-1".into(),
        "1\0".into(),
        "+1".into(),
        "--1".into(),
        "- 1".into(),
        "01".into(),
        "-01".into(),
        ".1".into(),
        "1.".into(),
        "1e".into(),
        "1e+".into(),
        "1e--1".into(),
        "1e1000001".into(),
        "1e-1000001".into(),
        "NaN".into(),
        "Infinity".into(),
        "-Infinity".into(),
        "0x10".into(),
        "1_000".into(),
        "١".into(),
        "１".into(),
        "−1".into(),
        "1\u{00a0}".into(),
        format!("1{}1", "2".repeat(63)),
        format!("1e{}", "9".repeat(16000)),
        "1".repeat(16385),
    ];
    // Exercise every control character and both signs without interpreting
    // whitespace or controls as part of the numeric grammar.
    for control in 0u8..=32 {
        invalid.push(format!("-12{}", char::from(control)));
        invalid.push(format!("{}-12", char::from(control)));
    }
    for raw in invalid {
        let result = std::panic::catch_unwind(|| parse_decimal(&raw));
        assert!(
            result.is_ok(),
            "decimal parser panicked on bounded malformed input"
        );
        assert!(
            result.unwrap().is_err(),
            "accepted malformed decimal {raw:?}"
        );
    }
}

#[test]
fn exact_signed_values_zero_and_exponent_boundaries_remain_supported() -> anyhow::Result<()> {
    for raw in [
        "0",
        "-0",
        "-0e9999999999",
        "-1",
        "-0.125",
        "1e1000000",
        "-1e-1000000",
        "1E+0000001",
        "123.450000",
        "1.000000000000000000000000000000000000000000000000000000000000001",
    ] {
        let result = std::panic::catch_unwind(|| parse_decimal(raw));
        assert!(result.is_ok(), "decimal parser panicked");
        validate_decimal(&result.unwrap()?)?;
    }
    assert_eq!(parse_decimal("-123.45000")?, parse_decimal("-1.2345e2")?);
    assert_eq!(parse_decimal("-0e9999999999")?, [0; 41]);
    Ok(())
}
