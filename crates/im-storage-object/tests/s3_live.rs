//! S3/MinIO 实连验证：默认忽略，设置 IM_OBJECT_* 后显式运行。
//! 这里只打印测试结果，不打印任何端点或凭据值。

use std::time::{SystemTime, UNIX_EPOCH};

use im_ports::ObjectStore;
use im_storage_object::S3ObjectStore;

#[test]
#[ignore = "requires IM_OBJECT_ENDPOINT / BUCKET / ACCESS_KEY / SECRET_KEY"]
fn s3_live_put_get_delete() {
    for name in [
        "IM_OBJECT_ENDPOINT",
        "IM_OBJECT_BUCKET",
        "IM_OBJECT_ACCESS_KEY",
        "IM_OBJECT_SECRET_KEY",
    ] {
        if std::env::var(name).is_err() {
            eprintln!("[skip] missing {name}");
            return;
        }
    }

    let store = S3ObjectStore::from_env().expect("s3 config");
    store.ensure_bucket().expect("ensure bucket");

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_millis();
    let key = format!("attachments/live-{stamp}.bin");
    let payload = b"drafftink-im sigv4 live test";

    store.put(&key, payload).expect("put object");
    let fetched = store.get(&key).expect("get object");
    assert_eq!(fetched, payload);
    store.delete(&key).expect("delete object");
    assert!(store.get(&key).is_err());

    eprintln!("[ok] S3 live put/get/delete");
}
