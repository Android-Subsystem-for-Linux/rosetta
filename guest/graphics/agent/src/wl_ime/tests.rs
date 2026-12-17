use std::collections::VecDeque;

use super::{MAX_COALESCED_COMMIT_BYTES, coalesce_pure_commits};
use crate::proto::pb;

fn commit_upd(text: &str, clear_preedit: bool) -> pb::ImeUpdate {
    pb::ImeUpdate {
        preedit_text: String::new(),
        commit_text: text.to_owned(),
        clear_preedit,
        delete_before_utf16: 0,
        delete_after_utf16: 0,
    }
}

#[test]
fn coalesce_merges_consecutive_pure_commits_and_stops_at_delete_or_preedit() {
    let mut q = VecDeque::from([
        commit_upd("e", true),
        commit_upd("llo", false),
        pb::ImeUpdate {
            preedit_text: "ni".into(),
            commit_text: String::new(),
            clear_preedit: false,
            delete_before_utf16: 0,
            delete_after_utf16: 0,
        },
        commit_upd("!", true),
    ]);
    let merged = coalesce_pure_commits(commit_upd("H", false), &mut q);
    assert_eq!(merged.commit_text, "Hello");
    assert!(merged.clear_preedit);
    assert_eq!(q.len(), 2);
    assert_eq!(q[0].preedit_text, "ni");

    // Preedit updates are never coalesced with subsequent commits.
    let preedit = q.pop_front().unwrap();
    let untouched = coalesce_pure_commits(preedit, &mut q);
    assert_eq!(untouched.preedit_text, "ni");
    assert_eq!(q.len(), 1);

    // Subsequent deletes stay separate from preceding pure commits.
    let mut q_del = VecDeque::from([pb::ImeUpdate {
        preedit_text: String::new(),
        commit_text: "x".into(),
        clear_preedit: true,
        delete_before_utf16: 2,
        delete_after_utf16: 0,
    }]);
    let before_del = coalesce_pure_commits(commit_upd("a", false), &mut q_del);
    assert_eq!(before_del.commit_text, "a");
    assert_eq!(q_del.len(), 1);
}

#[test]
fn coalesce_respects_byte_cap() {
    let big = "x".repeat(MAX_COALESCED_COMMIT_BYTES - 2);
    let mut q = VecDeque::from([commit_upd("ab", false), commit_upd("cd", false)]);
    let merged = coalesce_pure_commits(commit_upd(&big, false), &mut q);
    assert_eq!(merged.commit_text.len(), MAX_COALESCED_COMMIT_BYTES);
    assert_eq!(q.len(), 1);
    assert_eq!(q[0].commit_text, "cd");
}
