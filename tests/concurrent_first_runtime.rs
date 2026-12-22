use rong_test::*;
use std::sync::{Arc, Barrier};

// Alone in its file, so these are the first runtimes this process makes.
#[test]
fn threads_making_the_first_runtimes_at_once_each_get_a_working_one() {
    const THREADS: i32 = 8;
    let start = Arc::new(Barrier::new(THREADS as usize));
    let workers: Vec<_> = (0..THREADS)
        .map(|n| {
            let start = start.clone();
            std::thread::spawn(move || {
                start.wait();
                let runtime = RongJS::runtime();
                let context = runtime.context();
                context
                    .eval::<i32>(Source::from_bytes(format!("{n} * 2")))
                    .unwrap()
            })
        })
        .collect();
    for (n, worker) in workers.into_iter().enumerate() {
        assert_eq!(worker.join().unwrap(), n as i32 * 2);
    }
}
