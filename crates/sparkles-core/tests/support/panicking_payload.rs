/// A panic payload whose own destructor panics. An engine that drops the payload it
/// caught unwinds out of the query instead of returning an error.
struct PanickingPayload;

impl Drop for PanickingPayload {
    fn drop(&mut self) {
        panic!("panic payload destructor")
    }
}

fn panic_with_payload() -> ! {
    std::panic::panic_any(PanickingPayload)
}
