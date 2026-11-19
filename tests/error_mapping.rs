use axum::body::to_bytes;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use ece198_macroharder_azrust::error::AppError;
use ece198_macroharder_azrust::protocol::{Activity, Frame, FramesPacket, Quality, validate};

async fn json_body(app_err: AppError) -> (StatusCode, serde_json::Value, axum::http::HeaderMap) {
    let response = app_err.into_response();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    (status, json, headers)
}

#[test]
fn bad_request_maps_to_400() {
    let err = AppError::BadRequest("bad input".to_string());
    assert_eq!(err.code(), "bad_request");
    assert_eq!(err.status(), StatusCode::BAD_REQUEST);
}

#[test]
fn unauthorized_maps_to_401() {
    let err = AppError::Unauthorized("no creds".to_string());
    assert_eq!(err.code(), "unauthorized");
    assert_eq!(err.status(), StatusCode::UNAUTHORIZED);
}

#[test]
fn forbidden_maps_to_403() {
    let err = AppError::Forbidden("nope".to_string());
    assert_eq!(err.code(), "forbidden");
    assert_eq!(err.status(), StatusCode::FORBIDDEN);
}

#[test]
fn not_found_maps_to_404() {
    let err = AppError::NotFound("missing".to_string());
    assert_eq!(err.code(), "not_found");
    assert_eq!(err.status(), StatusCode::NOT_FOUND);
}

#[test]
fn conflict_maps_to_409() {
    let err = AppError::Conflict("exists".to_string());
    assert_eq!(err.code(), "conflict");
    assert_eq!(err.status(), StatusCode::CONFLICT);
}

#[test]
fn too_large_maps_to_413() {
    let err = AppError::TooLarge("huge".to_string());
    assert_eq!(err.code(), "too_large");
    assert_eq!(err.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[test]
fn invalid_frame_maps_to_422() {
    let err = AppError::InvalidFrame("bad frame".to_string());
    assert_eq!(err.code(), "invalid_frame");
    assert_eq!(err.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[test]
fn rate_limited_maps_to_429() {
    let err = AppError::RateLimited("slow down".to_string());
    assert_eq!(err.code(), "rate_limited");
    assert_eq!(err.status(), StatusCode::TOO_MANY_REQUESTS);
}

#[test]
fn internal_maps_to_500() {
    let err = AppError::Internal("boom".to_string());
    assert_eq!(err.code(), "internal");
    assert_eq!(err.status(), StatusCode::INTERNAL_SERVER_ERROR);
}

#[tokio::test]
async fn error_body_serializes_as_spec_shape() {
    let (status, json, _) = json_body(AppError::NotFound("missing thing".to_string())).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(json, serde_json::json!({"type": "error", "code": "not_found", "message": "missing thing"}));
}

#[tokio::test]
async fn rate_limited_includes_retry_after_header() {
    let (status, json, headers) = json_body(AppError::RateLimited("slow".to_string())).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(json["type"], "error");
    assert_eq!(json["code"], "rate_limited");
    assert!(headers.contains_key("retry-after"), "429 must carry Retry-After");
}

#[test]
fn from_protocol_validation_failure_produces_invalid_frame_422() {
    let bad = FramesPacket {
        boot_id: 7731902845112,
        frames: vec![Frame {
            seq: 41,
            ts: 1_790_000_000_000,
            dur: 5000,
            v: 2,
            battery: None,
            activity: Some(Activity {
                hr: Some(118),
                zone: Some("hyper".to_string()),
                reps: Some(3),
                intensity: Some(0.42),
                rpe: None,
                resting: None,
                request: None,
                alg: None,
                timed_s: None,
                quality: Some(Quality {
                    consistency: 0.88,
                    rom: 0.72,
                    smoothness: 0.80,
                }),
            }),
            location: None,
        }],
    };
    let reason = validate(&bad, 1_790_000_001_000).unwrap_err();
    let err = AppError::from_validation(reason);
    assert_eq!(err.code(), "invalid_frame");
    assert_eq!(err.status(), StatusCode::UNPROCESSABLE_ENTITY);
}
