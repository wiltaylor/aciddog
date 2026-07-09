/// `aicore _hook <harness> <event>` — invoked by harness hooks. Reads the
/// hook payload JSON from stdin, sends one `state.report` to the session
/// socket named by $AICORE_SOCKET, and always exits 0 so a broken socket
/// never breaks the harness.
pub fn run(_harness: &str, _event: &str) -> i32 {
    // Implemented with the adapters; must stay a no-op-on-failure fast path.
    0
}
