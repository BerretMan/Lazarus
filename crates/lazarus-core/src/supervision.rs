//! Keeps a connector alive: increasing delay between two attempts, panics contained.
use std::future::Future;
use std::time::Duration;

const MAX: Duration = Duration::from_secs(300);

/// Delay before attempt `n` (0, 1, 2…): 1 s, 2 s, 4 s… capped at 5 min, ± 25% so as not to synchronise the attempts.
pub fn delay(n: u32) -> Duration {
    let base = Duration::from_secs(1u64 << n.min(9)).min(MAX);
    let mut b = [0u8; 1];
    let _ = getrandom::fill(&mut b);
    base.mul_f32(0.75 + f32::from(b[0]) / 510.0)
}

/// Runs `f` in its own task; a panic becomes an ordinary error.
pub async fn contain<T: Send + 'static>(f: impl Future<Output = Result<T, String>> + Send + 'static) -> Result<T, String> {
    // If the caller is cancelled, the child task is too.
    struct Guard(tokio::task::AbortHandle);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let h = tokio::spawn(f);
    let _guard = Guard(h.abort_handle());
    match h.await {
        Ok(r) => r,
        Err(e) if e.is_panic() => Err("internal error of the connector".into()),
        Err(_) => Err("connector interrupted".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_delay() {
        for n in 0..40 {
            let d = delay(n);
            assert!(d >= Duration::from_millis(750) && d <= MAX.mul_f32(1.26), "{n} {d:?}");
        }
    }

    #[tokio::test]
    async fn panic_contained() {
        assert!(contain::<()>(async { panic!("test") }).await.is_err());
        assert_eq!(contain(async { Ok(3) }).await, Ok(3));
    }
}
