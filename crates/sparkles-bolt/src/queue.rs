//! The requests that wait between the reader and the executor of a connection (spec F29
//! §4.2). The reader sees a `RESET` as soon as it arrives, and the choice between the
//! summary of the running request and `IGNORED` is made once, under the queue's lock.

use crate::backend::{Account, Cancel};
use crate::message::{GOODBYE, RESET};
use crate::status::{Failure, Status};
use parking_lot::Mutex;
use std::collections::VecDeque;
use tokio::sync::Notify;

/// The most messages that wait.
pub const MAX_MESSAGES: usize = 1024;

pub struct Queue<A> {
    inner: Mutex<Inner<A>>,
    /// wakes the executor
    wake: Notify,
}

struct Inner<A> {
    messages: VecDeque<Vec<u8>>,
    /// the bytes of the waiting messages, which the limit of the queue counts
    bytes: usize,
    /// the memory of the waiting messages, whose buffers can be longer than they are
    held: usize,
    /// the memory of the message that is arriving
    arriving: usize,
    /// the memory of the message that the executor has taken and not decoded
    taken: usize,
    /// the resets that wait
    resets: usize,
    /// the most bytes of one message
    ceiling: usize,
    running: Option<Cancel>,
    closed: bool,
    fault: Option<Failure>,
    pong: Option<Vec<u8>>,
    /// charges the memory held, once a user has logged on
    account: Option<A>,
}

/// What the executor does next.
#[derive(Debug, PartialEq)]
pub enum Next {
    /// a message, and whether a `RESET` waits behind it
    Message(Vec<u8>, bool),
    /// the input cannot be read further
    Fault(Failure),
    /// the peer is gone
    Closed,
    /// only an answer to a ping is due
    Pong,
}

impl<A: Account> Queue<A> {
    pub fn new(ceiling: usize) -> Queue<A> {
        Queue {
            inner: Mutex::new(Inner {
                messages: VecDeque::new(),
                bytes: 0,
                held: 0,
                arriving: 0,
                taken: 0,
                resets: 0,
                ceiling,
                running: None,
                closed: false,
                fault: None,
                pong: None,
                account: None,
            }),
            wake: Notify::new(),
        }
    }

    /// The most bytes of one message now.
    pub fn ceiling(&self) -> usize {
        self.inner.lock().ceiling
    }

    /// Raise the limits of a user who has logged on, and charge what waits from now on.
    pub fn authenticate(&self, ceiling: usize, account: A) {
        let mut q = self.inner.lock();
        q.ceiling = ceiling;
        if q.account.is_none() {
            q.account = Some(account);
        }
        q.charge();
    }

    // ------------------------------------------------------------------ reader ------

    /// Add a message. `false` means that the reader must stop.
    pub fn push(&self, message: Vec<u8>) -> bool {
        let mut q = self.inner.lock();
        q.arriving = 0;
        if message == GOODBYE {
            // nothing before it matters to the client any more
            q.end();
            self.wake.notify_one();
            return false;
        }
        if q.messages.len() >= MAX_MESSAGES || q.bytes + message.len() > q.ceiling.saturating_mul(2)
        {
            q.fail(Failure::new(
                Status::InvalidRequest,
                "too many requests wait on this connection",
            ));
            self.wake.notify_one();
            return false;
        }
        q.bytes += message.len();
        q.held += message.capacity();
        if message == RESET {
            q.resets += 1;
            if let Some(c) = &q.running {
                c.cancel();
            }
        }
        q.messages.push_back(message);
        let charged = q.charge();
        self.wake.notify_one();
        charged
    }

    /// Account for the memory of a message that is not complete.
    pub fn arriving(&self, bytes: usize) -> bool {
        let mut q = self.inner.lock();
        if q.arriving == bytes {
            return true;
        }
        q.arriving = bytes;
        let charged = q.charge();
        if !charged {
            self.wake.notify_one();
        }
        charged
    }

    pub fn pong(&self, payload: Vec<u8>) {
        self.inner.lock().pong = Some(payload);
        self.wake.notify_one();
    }

    /// Stop with a failure, without the requests that wait.
    pub fn fault(&self, failure: Failure) {
        self.inner.lock().fail(failure);
        self.wake.notify_one();
    }

    /// Stop without an answer.
    pub fn close(&self) {
        self.inner.lock().end();
        self.wake.notify_one();
    }

    // ---------------------------------------------------------------- executor ------

    /// Wait for the next thing to do.
    pub async fn next(&self) -> Next {
        loop {
            if let Some(n) = self.poll() {
                return n;
            }
            self.wake.notified().await;
        }
    }

    fn poll(&self) -> Option<Next> {
        let mut q = self.inner.lock();
        q.running = None;
        q.dropped();
        if q.closed {
            return Some(Next::Closed);
        }
        if let Some(f) = q.fault.take() {
            return Some(Next::Fault(f));
        }
        if let Some(m) = q.messages.pop_front() {
            // the memory stays charged until the message is dropped
            q.bytes -= m.len();
            q.held -= m.capacity();
            q.taken = m.capacity();
            if m == RESET {
                q.resets -= 1;
                return Some(Next::Message(m, false));
            }
            let interrupted = q.resets > 0;
            return Some(Next::Message(m, interrupted));
        }
        q.pong.is_some().then_some(Next::Pong)
    }

    /// Release the charge of the message in hand, whose bytes have been dropped.
    pub fn decoded(&self) {
        self.inner.lock().dropped();
    }

    /// Whether no request waits.
    pub fn is_empty(&self) -> bool {
        self.inner.lock().messages.is_empty()
    }

    pub fn take_pong(&self) -> Option<Vec<u8>> {
        self.inner.lock().pong.take()
    }

    /// Name the flag that ends the request in hand. It is set at once when the request is
    /// already interrupted.
    pub fn begin(&self, cancel: &Cancel) {
        let mut q = self.inner.lock();
        if q.resets > 0 || q.closed || q.fault.is_some() {
            cancel.cancel();
        }
        q.running = Some(cancel.clone());
    }

    /// Choose the summary of the request in hand: its own, or `IGNORED` when a `RESET`
    /// has been read.
    pub fn settle(&self) -> bool {
        let mut q = self.inner.lock();
        q.running = None;
        q.resets == 0
    }
}

impl<A: Account> Inner<A> {
    /// Charge the memory held. Without the memory the connection fails.
    fn charge(&mut self) -> bool {
        let bytes = (self.held + self.arriving + self.taken) as u64;
        let Some(a) = &mut self.account else {
            return true;
        };
        if a.resize(bytes) {
            return true;
        }
        self.fail(Failure::new(
            Status::MemoryPool,
            "the server has no memory for the requests that wait on this connection",
        ));
        false
    }

    fn dropped(&mut self) {
        if self.taken > 0 {
            self.taken = 0;
            self.charge();
        }
    }

    fn drop_messages(&mut self) {
        self.messages.clear();
        (self.bytes, self.held, self.arriving, self.resets) = (0, 0, 0, 0);
        if let Some(a) = &mut self.account {
            a.resize(self.taken as u64);
        }
        if let Some(c) = &self.running {
            c.cancel();
        }
    }

    fn fail(&mut self, failure: Failure) {
        self.drop_messages();
        self.fault.get_or_insert(failure);
    }

    fn end(&mut self) {
        self.drop_messages();
        self.closed = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Limit(u64);

    impl Account for Limit {
        fn resize(&mut self, bytes: u64) -> bool {
            bytes <= self.0
        }

        fn held(&self) -> u64 {
            0
        }

        fn limit(&self) -> u64 {
            self.0
        }
    }

    fn queue() -> Queue<Limit> {
        Queue::new(100)
    }

    #[test]
    fn a_reset_interrupts_what_is_before_it() {
        let q = queue();
        assert!(q.push(vec![1]) && q.push(vec![2]));
        assert_eq!(q.poll(), Some(Next::Message(vec![1], false)));
        let cancel = Cancel::default();
        q.begin(&cancel);
        assert!(!cancel.is_cancelled());
        q.push(RESET.to_vec());
        q.push(vec![3]);
        assert!(cancel.is_cancelled());
        assert!(!q.settle());
        assert_eq!(q.poll(), Some(Next::Message(vec![2], true)));
        assert_eq!(q.poll(), Some(Next::Message(RESET.to_vec(), false)));
        assert_eq!(q.poll(), Some(Next::Message(vec![3], false)));
        // a choice that was made stays
        q.begin(&Cancel::default());
        assert!(q.settle());
        q.push(RESET.to_vec());
        assert_eq!(q.poll(), Some(Next::Message(RESET.to_vec(), false)));
        assert_eq!(q.poll(), None);
        // a RESET that comes between the take and the start still interrupts
        q.push(vec![4]);
        q.poll();
        q.push(RESET.to_vec());
        let cancel = Cancel::default();
        q.begin(&cancel);
        assert!(cancel.is_cancelled());
    }

    #[test]
    fn the_queue_is_bounded() {
        let q = queue();
        for _ in 0..MAX_MESSAGES {
            assert!(q.push(vec![]));
        }
        assert!(!q.push(vec![]));
        assert!(matches!(q.poll(), Some(Next::Fault(_))));
        let q = queue();
        assert!(q.push(vec![0; 100]) && q.push(vec![0; 100]));
        assert!(!q.push(vec![0]));
        assert!(matches!(q.poll(), Some(Next::Fault(_))));
        // what waits is charged after a logon
        let q = queue();
        q.authenticate(1000, Limit(150));
        assert!(q.push(vec![0; 100]) && q.arriving(50));
        assert!(!q.arriving(51));
        let Some(Next::Fault(f)) = q.poll() else {
            panic!()
        };
        assert_eq!(f.status, Status::MemoryPool);
    }

    /// Shows what the queue charges.
    struct Shown(Arc<AtomicU64>);

    impl Account for Shown {
        fn resize(&mut self, bytes: u64) -> bool {
            self.0.store(bytes, Ordering::Relaxed);
            true
        }

        fn held(&self) -> u64 {
            self.0.load(Ordering::Relaxed)
        }

        fn limit(&self) -> u64 {
            u64::MAX
        }
    }

    /// The spare room of a buffer is charged as long as the buffer exists, and does not
    /// count against the limit of the queue.
    #[test]
    fn a_message_is_charged_with_its_spare_room() {
        let message = |len: usize| {
            let mut m = Vec::with_capacity(1000);
            m.resize(len, 0);
            m
        };
        let size = message(0).capacity() as u64;
        let held = Arc::new(AtomicU64::new(0));
        let now = || held.load(Ordering::Relaxed);
        let q = Queue::new(100);
        q.authenticate(100, Shown(held.clone()));
        assert!(q.arriving(size as usize));
        assert_eq!(now(), size);
        // the end of a message does not change the charge of its buffer
        assert!(q.push(message(100)));
        assert_eq!(now(), size);
        assert!(q.push(message(100)));
        assert_eq!(now(), 2 * size);
        assert!(matches!(q.poll(), Some(Next::Message(..))));
        assert_eq!(now(), 2 * size);
        q.decoded();
        assert_eq!(now(), size);
        q.poll();
        q.decoded();
        assert_eq!(now(), 0);
        // the limit counts the bytes of the messages
        assert!(q.push(message(100)) && q.push(message(100)));
        assert!(!q.push(message(1)));
        assert_eq!(now(), 0);
    }

    /// A message is charged until the executor has dropped it.
    #[test]
    fn a_message_in_hand_stays_charged() {
        let held = Arc::new(AtomicU64::new(0));
        let now = || held.load(Ordering::Relaxed);
        let q = Queue::new(100);
        q.authenticate(100, Shown(held.clone()));
        q.push(vec![0; 30]);
        q.push(vec![0; 20]);
        assert_eq!(now(), 50);
        q.poll();
        assert_eq!(now(), 50);
        q.arriving(5);
        assert_eq!(now(), 55);
        q.decoded();
        assert_eq!(now(), 25);
        // a message that is dropped without decoding is released at the next take
        q.poll();
        assert_eq!(now(), 25);
        assert_eq!(q.poll(), None);
        assert_eq!(now(), 5);
        // the end of the connection leaves the message in hand
        q.push(vec![0; 40]);
        q.push(vec![0; 10]);
        q.poll();
        q.close();
        assert_eq!(now(), 40);
        q.decoded();
        assert_eq!(now(), 0);
    }

    #[test]
    fn a_goodbye_ends_everything() {
        let q = queue();
        q.push(vec![1]);
        let cancel = Cancel::default();
        q.begin(&cancel);
        assert!(!q.push(GOODBYE.to_vec()));
        assert!(cancel.is_cancelled());
        assert_eq!(q.poll(), Some(Next::Closed));
    }
}
