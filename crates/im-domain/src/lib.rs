//! 领域规则：只依赖 im-ports，可跨桌面 / 移动端复用。
//! 这里不碰 SQLite、网络、FFI，只做确定性计算。

use im_ports::{ConvId, ImError, MessageStatus, ReceiptKind, Seq};

/// 单聊会话 ID 确定性推导：A→B 与 B→A 落到同一会话，避免重复会话与分布式锁。
pub fn single_conv_id(a: &str, b: &str) -> Result<ConvId, ImError> {
    if a.is_empty() || b.is_empty() {
        return Err(ImError::invalid_argument("user_id"));
    }
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    Ok(format!("s_{lo}_{hi}"))
}

pub fn group_conv_id(group_id: &str) -> Result<ConvId, ImError> {
    if group_id.is_empty() {
        return Err(ImError::invalid_argument("group_id"));
    }
    Ok(format!("g_{group_id}"))
}

/// 可见但未读的消息数。新成员只从 join_seq 之后开始看。
pub fn unread_count(read_seq: Seq, recv_seq: Seq, join_seq: Seq) -> i64 {
    let floor = read_seq.max(join_seq);
    (recv_seq - floor).max(0)
}

/// 消息状态机。sent 为终态，避免 ACK 后回退。
pub fn can_transition(from: MessageStatus, to: MessageStatus) -> bool {
    use MessageStatus::*;
    match (from, to) {
        (Sending, Sent) | (Sending, Failed) | (Failed, Sending) => true,
        // 幂等：重复 ACK 同一状态时视为合法，由存储层判定是否 really update。
        (Sent, Sent) | (Failed, Failed) | (Sending, Sending) => true,
        _ => false,
    }
}

/// 累计 ACK 只能推进到最高连续完成位置；收到 101、103 不能确认到 103。
pub fn highest_contiguous_seq(received: &[Seq]) -> Seq {
    let mut seqs: Vec<Seq> = received.iter().copied().filter(|s| *s > 0).collect();
    seqs.sort_unstable();
    seqs.dedup();

    let mut cursor: Seq = 0;
    for seq in seqs {
        if seq == cursor + 1 {
            cursor = seq;
        } else if seq > cursor + 1 {
            break;
        }
    }
    cursor
}

/// 回执强度：确认 > 阅读 > 送达。弱回执不能覆盖强回执。
pub fn receipt_rank(kind: ReceiptKind) -> i64 {
    match kind {
        ReceiptKind::Delivered => 1,
        ReceiptKind::Read => 2,
        ReceiptKind::Confirmed => 3,
    }
}

/// 确认一条消息时，本地补齐阅读与送达回执，保证三层闭环一致。
pub fn implied_receipts(kind: ReceiptKind) -> &'static [ReceiptKind] {
    match kind {
        ReceiptKind::Delivered => &[ReceiptKind::Delivered],
        ReceiptKind::Read => &[ReceiptKind::Delivered, ReceiptKind::Read],
        ReceiptKind::Confirmed => &[
            ReceiptKind::Delivered,
            ReceiptKind::Read,
            ReceiptKind::Confirmed,
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_conv_id_is_symmetric() {
        assert_eq!(
            single_conv_id("teacher_1", "student_9").unwrap(),
            single_conv_id("student_9", "teacher_1").unwrap()
        );
        assert_eq!(
            single_conv_id("teacher_1", "student_9").unwrap(),
            "s_student_9_teacher_1"
        );
        assert!(single_conv_id("", "u").is_err());
    }

    #[test]
    fn group_conv_id_has_namespace() {
        assert_eq!(group_conv_id("grade3").unwrap(), "g_grade3");
        assert!(group_conv_id("").is_err());
    }

    #[test]
    fn unread_respects_join_seq() {
        assert_eq!(unread_count(10, 20, 0), 10);
        assert_eq!(unread_count(10, 20, 15), 5);
        assert_eq!(unread_count(25, 20, 0), 0);
    }

    #[test]
    fn status_transition_blocks_sent_rollback() {
        assert!(can_transition(
            MessageStatus::Sending,
            MessageStatus::Sent
        ));
        assert!(can_transition(
            MessageStatus::Sending,
            MessageStatus::Failed
        ));
        assert!(can_transition(
            MessageStatus::Failed,
            MessageStatus::Sending
        ));
        assert!(!can_transition(
            MessageStatus::Sent,
            MessageStatus::Failed
        ));
    }

    #[test]
    fn cumulative_ack_stops_at_gap() {
        assert_eq!(highest_contiguous_seq(&[1, 2, 3]), 3);
        assert_eq!(highest_contiguous_seq(&[1, 2, 4, 5]), 2);
        assert_eq!(highest_contiguous_seq(&[3, 2, 1]), 3);
        assert_eq!(highest_contiguous_seq(&[2, 3]), 0);
        assert_eq!(highest_contiguous_seq(&[]), 0);
    }

    #[test]
    fn confirmed_receipt_implies_weaker_ones() {
        assert_eq!(implied_receipts(ReceiptKind::Confirmed).len(), 3);
        assert_eq!(implied_receipts(ReceiptKind::Read).len(), 2);
        assert_eq!(implied_receipts(ReceiptKind::Delivered).len(), 1);
        assert!(receipt_rank(ReceiptKind::Confirmed) > receipt_rank(ReceiptKind::Read));
    }
}
