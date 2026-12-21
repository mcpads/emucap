use super::*;

fn sample(frame: u64) -> Frame {
    Frame {
        frame,
        profile: FIELD_BLOCK,
        opening: Position::default(),
        fence: json!({"output_width":256,"output_overscan":0,"rows_sha256":"native","output_sha256":"same"}),
        pixels: [0; 32],
        display: [0; 32],
        buffer: vec![0; 256 * 4],
        halt: None,
    }
}

#[test]
fn different_compression_is_visible_without_changing_the_observations() {
    let mut comparison = Comparison::default();
    let mut a = sample(1);
    let mut b = sample(1);
    for (frame, bytes, hash) in [(&mut a, 66_651, "first"), (&mut b, 121_368, "second")] {
        frame.fence["pixel_bytes"] = json!(bytes);
        frame.fence["pixels_sha256"] = json!(hash);
        frame.fence["display_bytes"] = json!(300);
        frame.fence["display_sha256"] = json!(hash);
    }
    comparison.observe(a, b).unwrap();
    let report = serde_json::to_value(comparison).unwrap();
    assert_eq!(report["frames"]["different"], 0);
    for key in ["pixel_records", "display_writers"] {
        assert_eq!(report[key]["compared"], 1);
        assert_eq!(report[key]["different"], 0);
        assert_eq!(report[key]["first_difference"], Value::Null);
        assert_eq!(report[key]["packed"]["different"], 1);
        assert_eq!(report[key]["packed"]["first_difference"]["frame"], 1);
    }
}

#[test]
fn decoded_records_and_oam_changes_are_detected_even_if_colors_match() {
    let mut comparison = Comparison::default();
    let mut a = sample(7);
    a.pixels = [1; 32];
    comparison.observe(a, sample(7)).unwrap();
    let mut b = sample(8);
    b.display = [2; 32];
    comparison.observe(sample(8), b).unwrap();
    let mut c = sample(9);
    c.fence["oam_commits"] = json!(1);
    comparison.observe(sample(9), c).unwrap();
    let report = serde_json::to_value(comparison).unwrap();
    assert_eq!(report["frames"]["different"], 3);
    assert_eq!(report["submitted_output"]["different"], 0);
    assert_eq!(report["pixel_records"]["different"], 1);
    assert_eq!(report["display_writers"]["different"], 2);
    assert_eq!(
        report["pixel_records"]["first_difference"]["first"]["decoded_sha256"],
        hex::encode([1; 32])
    );
    assert_eq!(
        report["display_writers"]["first_difference"]["second"]["decoded_sha256"],
        hex::encode([2; 32])
    );
}

#[test]
fn separate_first_output_from_invisible_writes_and_later_differences() {
    let mut comparison = Comparison::default();
    let mut b = sample(9);
    b.fence["rows_sha256"] = json!("other");
    comparison.observe(sample(9), b).unwrap();
    for n in 10..12 {
        let mut b = sample(n);
        b.fence["output_sha256"] = json!("changed");
        b.buffer[514..516].copy_from_slice(&0x1234u16.to_le_bytes());
        comparison.observe(sample(n), b).unwrap();
    }
    assert_eq!(comparison.frames.different, 3);
    assert_eq!(comparison.native_rows.different, 1);
    assert_eq!(comparison.frames.first_difference.unwrap()["frame"], 9);
    assert_eq!(comparison.submitted_output.different, 2);
    let d = comparison.submitted_output.first_difference.unwrap();
    assert_eq!(d["frame"], 10);
    assert_eq!(
        d["first_pixel"],
        json!({"x":1,"y":1,"first_bgr555":0,"second_bgr555":0x1234})
    );
    assert_eq!(comparison.shared_halts.last_frame, None);
}

#[test]
fn no_synthetic_field_observations_or_coordinates_across_profiles() {
    let mut comparison = Comparison::default();
    let mut b = sample(1);
    b.profile = DISPLAY_BLOCK;
    b.fence["output_width"] = json!(512);
    b.fence["output_sha256"] = json!("changed");
    b.buffer[0] = 1;
    comparison.observe(sample(1), b).unwrap();
    assert_eq!(comparison.fields.compared, 0);
    assert_eq!(comparison.display_writers.decoded.compared, 1);
    assert!(comparison
        .submitted_output
        .first_difference
        .as_ref()
        .unwrap()
        .get("first_pixel")
        .is_none());
    assert!(comparison.observe(sample(2), sample(3)).is_err());
    let mut c = sample(2);
    c.profile = super::super::BLOCK;
    assert!(comparison.observe(sample(2), c).is_err());
}

#[test]
fn scope_and_complete_movie_are_required_before_returning_a_match() {
    let receipt =
        json!({"origin":"reset_release","f_start":1,"f_end":3,"input_movie_sha256":"movie"});
    for (k, v) in [
        ("origin", json!("next_frame_boundary")),
        ("f_end", json!(4)),
        ("input_movie_sha256", Value::Null),
    ] {
        let mut peer = receipt.clone();
        peer[k] = v;
        let mut comparison = Comparison::default();
        comparison.frames.compared = 2;
        comparison.shared_halts.last_frame = Some(2);
        assert!(comparison.finish(receipt.clone(), peer).is_err());
    }
}
