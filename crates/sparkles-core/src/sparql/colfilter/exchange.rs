//! One producer evaluates a compiled predicate. One consumer compacts matching
//! row numbers in input order. A single queued mask bounds read-ahead. The input
//! and result belong to the caller, so the exchange retains no table slices.

use super::*;
use std::sync::mpsc::{TrySendError, sync_channel};
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(1);

fn exchange(
    ctx: &Ctx,
    table: &Table,
    exprs: &[Expr],
    mut consume: impl FnMut(usize) -> Result<()>,
    on_full: impl Fn() + Send,
) -> Result<bool> {
    if table.len <= PAR_THRESHOLD {
        return Ok(false);
    }
    let Some(compiled) = compile(ctx, table, exprs)? else {
        return Ok(false);
    };
    // One mask in each stage and one queued, plus channel metadata.
    let Some(_held) = ctx.try_charge_optional((3 * CHUNK_LEN + 1024) as u64) else {
        return Ok(false);
    };
    std::thread::scope(|scope| {
        let (tx, rx) = sync_channel(1);
        let producer = scope.spawn(move || -> Result<()> {
            let fallback = FallbackMap::new();
            let counters = ChunkCounters::default();
            for start in (0..table.len).step_by(CHUNK_LEN) {
                let mut part = [false; CHUNK_LEN];
                let n = (table.len - start).min(CHUNK_LEN);
                eval_chunk(
                    &compiled,
                    ctx,
                    table,
                    exprs,
                    &fallback,
                    &counters,
                    start,
                    &mut part[..n],
                )?;
                loop {
                    ctx.check()?;
                    match tx.try_send(part) {
                        Ok(()) => break,
                        Err(TrySendError::Full(mask)) => {
                            on_full();
                            part = mask;
                            std::thread::park_timeout(POLL);
                        }
                        Err(TrySendError::Disconnected(_)) => return Ok(()),
                    }
                }
            }
            Ok(())
        });
        // Drop the receiver before joining on *every* exit, including an early LIMIT.
        let result = (move || -> Result<()> {
            for (chunk, mask) in rx.into_iter().enumerate() {
                ctx.check()?;
                for (i, keep) in mask.into_iter().enumerate() {
                    if keep {
                        consume(chunk * CHUNK_LEN + i)?;
                    }
                }
            }
            Ok(())
        })();
        let produced = producer.join().expect("filter worker panicked");
        result.and(produced).map(|()| true)
    })
}

#[test]
fn bounded_filter_preserves_order_and_exits_when_full() {
    use super::tests::{make_ctx, parse_filter, table_from_cols};
    use std::sync::atomic::AtomicBool;

    let (_store, ctx) = make_ctx();
    let x = ctx.var("x");
    let exprs = parse_filter(&ctx, "(?x > 7 && ?x < 19000) || !BOUND(?x)");
    let table = |n| {
        table_from_cols(
            vec![x],
            vec![
                (0..n)
                    .map(|i| {
                        if i % 997 == 0 {
                            Id::UNDEF
                        } else {
                            Id::from_i64(i as i64).unwrap()
                        }
                    })
                    .collect(),
            ],
        )
    };
    assert!(
        !exchange(
            &ctx,
            &table(PAR_THRESHOLD),
            &exprs,
            |_| unreachable!(),
            || {}
        )
        .unwrap()
    );
    let t = table(PAR_THRESHOLD + 5001);
    let expected = crate::sparql::exec::evaluate_mask_scalar(&ctx, &t, &exprs).unwrap();
    let mut rows = Vec::new();
    assert!(
        exchange(
            &ctx,
            &t,
            &exprs,
            |i| {
                rows.push(i);
                Ok(())
            },
            || {}
        )
        .unwrap()
    );
    assert!(
        rows.into_iter().eq(expected
            .into_iter()
            .enumerate()
            .filter_map(|(i, b)| b.then_some(i)))
    );
    let (tx, rx) = sync_channel(1);
    let stalled = AtomicBool::new(false);
    let mut cancelled = None;
    let before = ctx.memory_room();
    let result = exchange(
        &ctx,
        &t,
        &exprs,
        |_| {
            if cancelled.is_none() {
                stalled.store(true, AtomicOrdering::Release);
                rx.recv_timeout(Duration::from_secs(5)).unwrap();
                cancelled = Some(Instant::now());
                ctx.cancel.store(true, AtomicOrdering::Relaxed);
            }
            Ok(())
        },
        || {
            if stalled.load(AtomicOrdering::Acquire) {
                let _ = tx.try_send(());
            }
        },
    );
    let elapsed = cancelled.unwrap().elapsed();
    eprintln!("one-slot exchange cancelled and joined in {elapsed:?}");
    assert!(matches!(result, Err(crate::Error::Cancelled)));
    assert!(elapsed < Duration::from_secs(2));
    assert_eq!(ctx.memory_room(), before);
}
