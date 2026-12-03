use grid_store::state_file::{AccountIdentity, AccountState};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub struct TestDir(PathBuf);
impl TestDir {
    pub fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "grid-state-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TestDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Strategy {
    pub prices: Vec<String>,
    pub stopped: bool,
    pub pending_orders: Vec<String>,
    pub lowest_buy_index: usize,
}
pub fn identity() -> AccountIdentity {
    AccountIdentity {
        exchange_id: "mock".into(),
        account_id: "account".into(),
    }
}
pub fn state(at: u64) -> AccountState<Strategy> {
    AccountState::new(
        identity(),
        BTreeMap::from([(
            "BTC-USDT".into(),
            Strategy {
                prices: vec!["900".into(), "910".into()],
                stopped: false,
                pending_orders: vec!["grid-42".into()],
                lowest_buy_index: 0,
            },
        )]),
        at,
    )
}
