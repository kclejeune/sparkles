#![no_main]

use libfuzzer_sys::fuzz_target;
use sparkles_bolt::state::{Done, MAX_RESULTS, Machine, State, Step};
use sparkles_bolt::{Failure, Status, Version};

// A sequence of messages, each after a byte for its length and one for how the server
// ends it.
fuzz_target!(|data: &[u8]| {
    let Some((version, mut data)) = data.split_first() else {
        return;
    };
    let mut machine = Machine::new(Version::ALL[usize::from(*version) % 3]);
    while let [size, end, rest @ ..] = data {
        let (message, rest) = rest.split_at(rest.len().min((*size).into()));
        data = rest;
        if end % 16 == 15 && machine.results() > 0 {
            machine.expire(Failure::new(Status::TimedOut, "late"));
            assert_eq!(machine.results(), 0);
        }
        let before = machine.state();
        match machine.accept(message, u64::MAX, &mut |_| true) {
            Step::Perform { .. } => {
                assert_ne!(before, State::Defunct);
                match end % 4 {
                    0 => {
                        machine.failed();
                    }
                    1 => machine.done(Done::Paused),
                    _ => machine.done(Done::Finished),
                }
            }
            Step::Ignore => assert_eq!(before, State::Failed),
            Step::Refuse { close, .. } => {
                assert_eq!(machine.results(), 0);
                assert_eq!(close, machine.state() == State::Defunct);
            }
            Step::Close => assert_eq!(machine.state(), State::Defunct),
        }
        assert!(machine.results() <= MAX_RESULTS);
        if machine.state() == State::Defunct {
            break;
        }
    }
});
