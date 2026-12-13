//! contracts 接入冒烟测试：证明本 crate 能编译并消费 FileRef / EventEnvelope。
//!
//! 只验证跨产品契约的最小可用面（wire 形状、校验、topic），
//! 不涉及 IM 会话/回执等领域逻辑——那属于 im-domain / im-core 的单测。

use chrono::{Duration, Utc};
use drafftink_contracts::{
    Actor, ActorRole, Capability, CapabilityClaims, EventEnvelope, EventPayload, FileRef, Scope,
    SCHEMA_VERSION,
};

fn file_ref() -> FileRef {
    FileRef {
        file_id: "file-1".into(),
        object_key: "d/school-1/ab/cd/abcdef".into(),
        content_hash: "a".repeat(64),
        size_bytes: 1024,
        mime: "application/pdf".into(),
        version_id: None,
        capability_jti: None,
    }
}

#[test]
fn file_ref_smoke_round_trip_and_wire_shape() {
    let f = file_ref();
    assert!(f.is_well_formed());
    let json = serde_json::to_string(&f).unwrap();
    assert!(json.contains("\"fileId\""), "wire 必须是 camelCase: {json}");
    let back: FileRef = serde_json::from_str(&json).unwrap();
    assert_eq!(back, f);
}

#[test]
fn event_envelope_smoke_validate_and_topic() {
    let envelope = EventEnvelope {
        event_id: "evt-1".into(),
        schema_version: SCHEMA_VERSION,
        occurred_at: Utc::now(),
        actor: Actor::new("teacher-1", ActorRole::Teacher, Scope::new("school-1")),
        payload: EventPayload::FileUploaded {
            school_id: "school-1".into(),
            file_id: "file-1".into(),
            content_hash: "a".repeat(64),
        },
        causes: vec![],
    };
    assert!(envelope.validate().is_ok());
    assert_eq!(envelope.topic(), "file.uploaded");
}

#[test]
fn capability_claims_smoke_not_expired() {
    let claims = CapabilityClaims {
        aud: "drive".into(),
        sub: "teacher-1".into(),
        jti: "jti-1".into(),
        exp: Utc::now() + Duration::minutes(10),
        scope: Scope::new("school-1"),
        permission: Capability::Viewer,
        resource: Some("file-1".into()),
    };
    assert!(claims
        .validate_at(Utc::now(), "drive", Some("file-1"))
        .is_ok());
}
