//! Garde un connecteur en vie : délai croissant entre deux essais, paniques contenues.
use std::future::Future;
use std::time::Duration;

const MAX: Duration = Duration::from_secs(300);

/// Délai avant l'essai `n` (0, 1, 2…) : 1 s, 2 s, 4 s… plafonné à 5 min, ± 25 % pour ne pas synchroniser les essais.
pub fn delai(n: u32) -> Duration {
    let base = Duration::from_secs(1u64 << n.min(9)).min(MAX);
    let mut b = [0u8; 1];
    let _ = getrandom::fill(&mut b);
    base.mul_f32(0.75 + f32::from(b[0]) / 510.0)
}

/// Exécute `f` dans sa propre tâche ; une panique devient une erreur ordinaire.
pub async fn contenir<T: Send + 'static>(f: impl Future<Output = Result<T, String>> + Send + 'static) -> Result<T, String> {
    // Si l'appelant est annulé, la tâche fille l'est aussi.
    struct Garde(tokio::task::AbortHandle);
    impl Drop for Garde {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let h = tokio::spawn(f);
    let _garde = Garde(h.abort_handle());
    match h.await {
        Ok(r) => r,
        Err(e) if e.is_panic() => Err("erreur interne du connecteur".into()),
        Err(_) => Err("connecteur interrompu".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delai_borne() {
        for n in 0..40 {
            let d = delai(n);
            assert!(d >= Duration::from_millis(750) && d <= MAX.mul_f32(1.26), "{n} {d:?}");
        }
    }

    #[tokio::test]
    async fn panique_contenue() {
        assert!(contenir::<()>(async { panic!("test") }).await.is_err());
        assert_eq!(contenir(async { Ok(3) }).await, Ok(3));
    }
}
