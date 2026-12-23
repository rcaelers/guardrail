//! Compact activity behind the version picker and the trend column.
//! Never cache report bodies, attachment metadata or authorization decisions.
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use serde_json::Value;
use surrealdb::{Surreal, engine::any::Any};
use time::OffsetDateTime;
use tokio::sync::Mutex;

#[derive(Default)]
pub(crate) struct Activity {
    pub versions: BTreeSet<String>,
    pub groups: HashMap<String, GroupActivity>,
}

#[derive(Default)]
pub(crate) struct GroupActivity {
    pub count: usize,
    pub trend: [u64; 14],
    pub versions: HashMap<String, VersionMatch>,
}

pub(crate) struct VersionMatch {
    pub count: usize,
    pub latest_id: String,
    latest_at: OffsetDateTime,
}

impl VersionMatch {
    pub fn record(group: &mut GroupActivity, version: &str, id: String, at: OffsetDateTime) {
        let entry = group
            .versions
            .entry(version.to_owned())
            .or_insert_with(|| Self {
                count: 0,
                latest_id: id.clone(),
                latest_at: at,
            });
        entry.count += 1;
        // Match the events endpoint's ORDER BY created_at DESC, id ASC.
        if at > entry.latest_at || (at == entry.latest_at && id < entry.latest_id) {
            entry.latest_at = at;
            entry.latest_id = id;
        }
    }
}

struct Entry {
    db: Weak<Surreal<Any>>,
    product: String,
    inserted: Instant,
    groups: Vec<(String, u64, String)>,
    activity: Arc<Activity>,
}

#[derive(Default, Clone)]
pub(crate) struct ActivityCache(Arc<Mutex<VecDeque<Entry>>>);

impl ActivityCache {
    // Every lookup requires the current RLS-filtered groups, before filtering
    // or pagination. Imports, merges and deletions change this signature.
    pub async fn get_or_load<F, E>(
        &self,
        db: &Arc<Surreal<Any>>,
        product: &str,
        rows: &[Value],
        load: F,
    ) -> Result<Arc<Activity>, E>
    where
        F: Future<Output = Result<Activity, E>>,
    {
        if rows.is_empty() {
            return load.await.map(Arc::new);
        }
        let groups: Vec<_> = rows
            .iter()
            .map(|g| {
                (
                    g["id"].as_str().unwrap_or_default().to_owned(),
                    g["count"].as_u64().unwrap_or_default(),
                    g["lastSeen"].as_str().unwrap_or_default().to_owned(),
                )
            })
            .collect();
        let db = Arc::downgrade(db);
        let same_scope = |e: &Entry| e.db.ptr_eq(&db) && e.product == product;
        {
            let mut entries = self.0.lock().await;
            entries.retain(|e| {
                e.db.strong_count() > 0 && e.inserted.elapsed() < Duration::from_secs(120)
            });
            if let Some(hit) = entries.iter().find(|e| same_scope(e) && e.groups == groups) {
                return Ok(hit.activity.clone());
            }
        }
        // Never hold the cache lock while waiting for SurrealDB.
        let activity = Arc::new(load.await?);
        let mut entries = self.0.lock().await;
        entries.retain(|e| !same_scope(e));
        entries.truncate(15);
        entries.push_front(Entry {
            db,
            product: product.to_owned(),
            inserted: Instant::now(),
            groups,
            activity: activity.clone(),
        });
        Ok(activity)
    }
}
