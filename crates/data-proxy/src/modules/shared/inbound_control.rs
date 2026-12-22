use tokio::sync::mpsc;

/// Drains uncommon inbound events (venue error frames) on a separate task so
/// the WebSocket tick callback stays plain synchronous code.
pub struct InboundControl<A> {
	queue: mpsc::UnboundedSender<A>,
}

impl<A> InboundControl<A> {
	pub fn offer(&self, event: A) {
		let _ = self.queue.send(event);
	}
}

/// `forkInboundControl(handle)`. Must be called inside a tokio runtime.
pub fn fork_inbound_control<A, F>(mut handle: F) -> InboundControl<A>
where
	A: Send + 'static,
	F: FnMut(A) + Send + 'static,
{
	let (queue, mut events) = mpsc::unbounded_channel();
	tokio::spawn(async move {
		while let Some(event) = events.recv().await {
			handle(event);
		}
	});
	InboundControl { queue }
}
