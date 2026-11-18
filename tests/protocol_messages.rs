use ece198_macroharder_azrust::protocol::{
    Command, CommandAckStatus, DeviceMessage, ServerMessage,
};

#[test]
fn hello_without_token_round_trips() {
    let m: DeviceMessage =
        serde_json::from_str(r#"{"type":"hello","boot_id":7731902845112}"#).unwrap();
    assert!(matches!(m, DeviceMessage::Hello { boot_id: 7731902845112, token: None }));
    assert_eq!(
        serde_json::to_string(&m).unwrap(),
        r#"{"type":"hello","boot_id":7731902845112}"#
    );
}

#[test]
fn hello_with_token_round_trips() {
    let m: DeviceMessage = serde_json::from_str(
        r#"{"type":"hello","boot_id":1,"token":"abc"}"#,
    )
    .unwrap();
    assert!(matches!(m, DeviceMessage::Hello { boot_id: 1, token: Some(_) }));
}

#[test]
fn welcome_with_null_acked_seq_serializes() {
    let m = ServerMessage::Welcome {
        server_time: 1790000001120,
        acked_seq: None,
    };
    assert_eq!(
        serde_json::to_string(&m).unwrap(),
        r#"{"type":"welcome","server_time":1790000001120,"acked_seq":null}"#
    );
}

#[test]
fn ack_round_trips() {
    let json = r#"{"type":"ack","boot_id":7731902845112,"acked_seq":41,"server_time":1790000005130}"#;
    let m: ServerMessage = serde_json::from_str(json).unwrap();
    assert!(matches!(m, ServerMessage::Ack { acked_seq: 41, .. }));
    assert_eq!(serde_json::to_string(&m).unwrap(), json);
}

#[test]
fn set_block_command_serializes_exact_shape() {
    let m = ServerMessage::Command {
        cmd_id: 54,
        cmd: Command::SetBlock {
            block: "strength".to_string(),
        },
    };
    assert_eq!(
        serde_json::to_string(&m).unwrap(),
        r#"{"type":"command","cmd_id":54,"cmd":"set_block","block":"strength"}"#
    );
}

#[test]
fn set_zone_command_serializes_exact_shape() {
    let m = ServerMessage::Command {
        cmd_id: 55,
        cmd: Command::SetZone {
            low_bpm: 96,
            high_bpm: 120,
        },
    };
    assert_eq!(
        serde_json::to_string(&m).unwrap(),
        r#"{"type":"command","cmd_id":55,"cmd":"set_zone","low_bpm":96,"high_bpm":120}"#
    );
}

#[test]
fn set_exercise_command_serializes_exact_shape() {
    let m = ServerMessage::Command {
        cmd_id: 56,
        cmd: Command::SetExercise {
            exercise: "goblet_squat".to_string(),
            category: Some("squat_lunge".to_string()),
            tracking: None,
            target_reps: Some(15),
        },
    };
    // No tracking: the field is omitted, so older bands see the v0.2 shape.
    assert_eq!(
        serde_json::to_string(&m).unwrap(),
        r#"{"type":"command","cmd_id":56,"cmd":"set_exercise","exercise":"goblet_squat","category":"squat_lunge","target_reps":15}"#
    );
}

#[test]
fn set_exercise_command_carries_tracking() {
    let m = ServerMessage::Command {
        cmd_id: 57,
        cmd: Command::SetExercise {
            exercise: "wall_sit".to_string(),
            category: Some("squat_lunge".to_string()),
            tracking: Some("hold".to_string()),
            target_reps: None,
        },
    };
    assert_eq!(
        serde_json::to_string(&m).unwrap(),
        r#"{"type":"command","cmd_id":57,"cmd":"set_exercise","exercise":"wall_sit","category":"squat_lunge","tracking":"hold"}"#
    );
}

#[test]
fn set_exercise_without_tracking_still_parses() {
    // Commands queued before the upgrade have no tracking field.
    let m: ServerMessage = serde_json::from_str(
        r#"{"type":"command","cmd_id":58,"cmd":"set_exercise","exercise":"goblet_squat","category":"squat_lunge"}"#,
    )
    .unwrap();
    match m {
        ServerMessage::Command { cmd: Command::SetExercise { tracking, .. }, .. } => {
            assert_eq!(tracking, None)
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn cue_command_serializes_exact_shape() {
    let m = ServerMessage::Command {
        cmd_id: 57,
        cmd: Command::Cue {
            kind: "over_zone".to_string(),
        },
    };
    assert_eq!(
        serde_json::to_string(&m).unwrap(),
        r#"{"type":"command","cmd_id":57,"cmd":"cue","kind":"over_zone"}"#
    );
}

#[test]
fn all_command_ack_statuses_round_trip() {
    for status in ["applied", "ignored", "error"] {
        let json = format!(r#"{{"type":"command_ack","cmd_id":55,"status":"{status}"}}"#);
        let m: DeviceMessage = serde_json::from_str(&json).unwrap();
        let expected = match status {
            "applied" => CommandAckStatus::Applied,
            "ignored" => CommandAckStatus::Ignored,
            _ => CommandAckStatus::Error,
        };
        assert!(matches!(
            m,
            DeviceMessage::CommandAck { cmd_id: 55, status: s } if s == expected
        ));
    }
}

#[test]
fn unknown_device_message_type_is_ignored_not_rejected() {
    let m: DeviceMessage = serde_json::from_str(
        r#"{"type":"future_msg","new_field":[1,2,3]}"#,
    )
    .unwrap();
    assert!(matches!(m, DeviceMessage::Ignored));
}

#[test]
fn error_message_round_trips() {
    let json = r#"{"type":"error","code":"invalid_frame","message":"frames[2].seq is not increasing"}"#;
    let m: ServerMessage = serde_json::from_str(json).unwrap();
    assert!(matches!(m, ServerMessage::Error { .. }));
    assert_eq!(serde_json::to_string(&m).unwrap(), json);
}
