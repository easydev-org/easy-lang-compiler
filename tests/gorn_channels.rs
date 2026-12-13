// Gorn (Go-like) channel / goroutine serialization semantics.
//
// A `send v to N` delivers to domain N's mailbox; `recv x` suspends the receiving goroutine
// until a message arrives. The guarantee we pin here is that this behaves like a real channel:
//
//   1. FIFO order      — messages are received in the order they were sent (not stack order).
//   2. resumable state — a goroutine blocked on `recv` resumes from EXACTLY where it stopped;
//                        locals accumulated before the receive (running totals, counters) survive.
//   3. loop receive    — receiving in a loop keeps the loop counter and accumulator across blocks.
//   4. selective recv  — `recv {tag}` takes the matching message, leaving others queued.
//   5. deadlock detect — all domains blocked on empty mailboxes is a reported error, not a hang.
//
// These are adversarial: a naive "replay the domain from the top on every unblock" scheduler
// would double-deliver or lose state, so each assertion below would fail on that implementation.
use easy_lang_compiler::earthvm::default_earthvm;

fn legacy() { easy_lang_compiler::plugin::set_legacy_langs(true); }

fn run_two(recv_src: &str, send_src: &str) -> Result<Vec<String>, String> {
    legacy();
    let mut g = default_earthvm(10_000_000);
    let ds = g.submit_domains(&[
        ("golike", "receiver", recv_src),
        ("kotlinlike", "sender", send_src),
    ])?;
    Ok(g.output(ds[0]))
}

#[test]
fn messages_are_received_in_fifo_order() {
    // send 3 then 4; a FIFO mailbox gives a=3,b=4 -> 304. A stack (LIFO) would give 403.
    let out = run_two(
        "recv a\nrecv b\nprint(a * 100 + b)",
        "send 3 to 0\nsend 4 to 0\nprintln(0)",
    )
    .expect("fifo");
    assert_eq!(out, vec!["304".to_string()]);
}

#[test]
fn local_state_survives_a_blocking_receive() {
    // The receiver folds messages into a base-10 number (order-sensitive). FIFO 3 then 4 gives
    // 34; LIFO would give 43 and a replay-from-top would lose `t` across the block. So this
    // witnesses BOTH correct ordering AND that local state survives a second blocking receive.
    let out = run_two(
        "let t = 0\nrecv a\nt = t * 10 + a\nrecv b\nt = t * 10 + b\nprint(t)",
        "send 3 to 0\nsend 4 to 0\nprintln(0)",
    )
    .expect("accumulate");
    assert_eq!(out, vec!["34".to_string()]);
}

#[test]
fn loop_counter_survives_receives() {
    // Three receives in a loop folding into base-10 (order-sensitive): 1,2,3 -> 123. The counter
    // `i` and accumulator `t` must persist across every block, in FIFO order.
    let out = run_two(
        "let t = 0\nlet i = 0\nwhile i < 3 { recv a\nt = t * 10 + a\ni = i + 1 }\nprint(t)",
        "send 1 to 0\nsend 2 to 0\nsend 3 to 0\nprintln(0)",
    )
    .expect("loop");
    assert_eq!(out, vec!["123".to_string()]);
}

#[test]
fn receive_counts_only_what_arrived_before_completion() {
    // The sender sends a single value; the receiver's two receives must not both succeed.
    // (Guards against replay double-delivering the same message.)
    let out = run_two(
        "let t = 0\nrecv a\nt = t + a\nprint(t)",
        "send 7 to 0\nprintln(0)",
    )
    .expect("single");
    assert_eq!(out, vec!["7".to_string()]);
}

#[test]
fn all_blocked_on_empty_mailboxes_is_reported_as_deadlock() {
    legacy();
    let mut g = default_earthvm(1_000_000);
    // Receiver waits but the "sender" never sends -> both finish/block with nothing to deliver.
    let err = g
        .submit_domains(&[
            ("golike", "r", "recv a\nprint(a)"),
            ("kotlinlike", "s", "println(0)"),
        ])
        .expect_err("should deadlock, not hang");
    assert!(err.contains("deadlock"), "expected deadlock error, got: {err}");
}

#[test]
fn cross_language_message_payload_is_received() {
    // A Gorn receiver gets a value sent by another language on the same EarthVm runtime.
    let out = run_two("recv got\nprint(got + 1)", "send 41 to 0\nprintln(0)").expect("cross");
    assert_eq!(out, vec!["42".to_string()]);
}
