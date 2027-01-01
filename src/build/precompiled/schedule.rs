//! Claim complete products without waiting behind an unrelated producer.
use super::{Recipe, Stats, artifact::Hit, products::Product};
use crate::store;
use anyhow::{Result, ensure};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub(super) struct Target<'a> {
    pub entry: PathBuf,
    pub recipe: &'a Recipe,
}

pub(super) struct Batch<'a> {
    pub products: Vec<&'a Product>,
    pub claims: Vec<(Target<'a>, store::Lock)>,
    pub blockers: usize,
}

pub(super) enum Next<'a> {
    Build(Batch<'a>),
    Wait(BTreeSet<&'a str>),
    Done,
}

pub(super) struct Queue<'a> {
    pub products: &'a [Product],
    pub environment: &'a str,
    pub pending: BTreeMap<&'a str, Target<'a>>,
}

impl<'a> Queue<'a> {
    pub fn claim(&mut self, hits: &mut Vec<Hit>, stats: &mut Stats) -> Result<Next<'a>> {
        if self.pending.is_empty() {
            return Ok(Next::Done);
        }
        let mut locks = BTreeMap::new();
        let mut busy = BTreeSet::new();
        let mut products = Vec::new();
        // A native product builds its whole transitive closure. Never request
        // one if another process owns even one of its missing libraries.
        'product: for product in self.products {
            if product.modules.iter().any(|m| busy.contains(m.as_str())) {
                continue;
            }
            let mut acquired = Vec::new();
            for name in &product.modules {
                let Some(target) = self.pending.get(name.as_str()) else {
                    continue;
                };
                if locks.contains_key(name.as_str()) {
                    continue;
                }
                let Some(lock) = store::try_lock(&target.entry.with_extension("lock"))? else {
                    // Drop this product's tentative locks, keeping only the
                    // ones already reserved by independently runnable products.
                    busy.insert(name.as_str());
                    stats.contended.insert(name.clone());
                    continue 'product;
                };
                // The previous owner may have published since our initial lookup.
                if let Some(hit) = target.recipe.lookup(&target.entry, self.environment) {
                    self.pending.remove(name.as_str());
                    stats.joined.push(name.clone());
                    stats.reused.push(name.clone());
                    hits.push(hit);
                } else {
                    acquired.push((name.as_str(), lock));
                }
            }
            if !acquired.is_empty() {
                products.push(product);
                locks.extend(acquired);
            }
        }
        if !locks.is_empty() {
            if !stats.coalesced && stats.batches.is_empty() && self.coalesce(&locks, &busy)? {
                // Dropping all tentative locks here lets the next pass reclaim
                // the entire set, including work abandoned by a failed writer.
                stats.coalesced = true;
                return Ok(Next::Wait(busy));
            }
            let claims = locks
                .into_iter()
                .map(|(name, lock)| (self.pending.remove(name).unwrap(), lock))
                .collect();
            return Ok(Next::Build(Batch {
                products,
                claims,
                blockers: busy.len(),
            }));
        }
        if self.pending.is_empty() {
            return Ok(Next::Done);
        }
        ensure!(!busy.is_empty(), "no product for pending library");
        Ok(Next::Wait(busy))
    }

    // A second native invocation repeats graph planning, SDK work and linking.
    // Under contention on multiple keys, delay a smaller opening batch for
    // one wakeup. Never delay for a single blocker or a tie.
    fn coalesce(&self, ready: &BTreeMap<&str, store::Lock>, busy: &BTreeSet<&str>) -> Result<bool> {
        if busy.len() < 2 || self.pending.len() <= 2 * ready.len() + busy.len() {
            return Ok(false);
        }
        // A blocked product may include more libraries already being built
        // by another process. Count only absent, unclaimed modules. This is
        // a scheduling estimate, never evidence that a library is usable.
        let mut deferred = 0;
        for (&name, target) in &self.pending {
            if ready.contains_key(name) || busy.contains(name) || target.entry.try_exists()? {
                continue;
            }
            if store::try_lock(&target.entry.with_extension("lock"))?.is_some() {
                deferred += 1;
                if deferred > ready.len() {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    // Hold no claims here. The next pass checks the bytes under lock even
    // when an owner exits without publishing.
    pub fn wait(&self, busy: BTreeSet<&str>, stats: &mut Stats) -> Result<()> {
        let names = busy.into_iter().collect::<Vec<_>>();
        eprintln!(
            "swiftdepot: waiting for {} from another build",
            names.join(", ")
        );
        let start = Instant::now();
        let paths = names
            .iter()
            .map(|name| self.pending[name].entry.with_extension("lock"))
            .collect::<Vec<_>>();
        if let [path] = paths.as_slice() {
            // All remaining products depend on this key. Let the kernel wake us.
            drop(store::lock(path)?);
        } else {
            // Advisory locks have no wait-any operation. Recheck just the
            // blockers at a bounded rate so a slow owner can't stall a
            // different product whose last dependency is now available.
            'waiting: loop {
                for path in &paths {
                    if store::try_lock(path)?.is_some() {
                        break 'waiting;
                    }
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        stats.wait_ms += start.elapsed().as_millis();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::precompiled::Layout;
    use std::fs;
    use std::path::Path;

    fn recipe(name: &str) -> Recipe {
        Recipe {
            identity: "package".into(),
            module: name.into(),
            layout: Layout::Link,
            inputs: BTreeMap::from([("package".into(), "a".repeat(64))]),
        }
    }

    fn product(name: &str, modules: &[&str]) -> Product {
        Product {
            identity: "package".into(),
            name: name.into(),
            modules: modules.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn queue<'a>(root: &Path, recipes: &'a [Recipe], products: &'a [Product]) -> Queue<'a> {
        Queue {
            environment: "test",
            products,
            pending: recipes
                .iter()
                .map(|r| {
                    (
                        r.module.as_str(),
                        Target {
                            entry: root.join(&r.module),
                            recipe: r,
                        },
                    )
                })
                .collect(),
        }
    }

    fn names(batch: &Batch<'_>) -> Vec<String> {
        batch
            .claims
            .iter()
            .map(|(t, _)| t.recipe.module.clone())
            .collect()
    }

    #[test]
    fn blocked_import_does_not_reserve_its_consumers_or_split_ready_products() -> Result<()> {
        let root = tempfile::tempdir()?;
        let recipes = ["A", "B", "Base", "Kit", "Leaf"].map(recipe);
        let products = [
            product("Kit", &["Base", "Kit", "Leaf"]),
            product("A", &["A", "Base"]),
            product("B", &["B", "Base"]),
        ];
        let mut queue = queue(root.path(), &recipes, &products);
        let mut hits = Vec::new();
        let mut stats = Stats::default();
        let owner = store::lock(&root.path().join("Leaf.lock"))?;
        let Next::Build(batch) = queue.claim(&mut hits, &mut stats)? else {
            panic!("expected ready work")
        };
        assert_eq!(names(&batch), ["A", "B", "Base"]);
        assert_eq!(batch.blockers, 1);
        assert_eq!(
            batch
                .products
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>(),
            ["A", "B"]
        );
        assert!(store::try_lock(&root.path().join("Base.lock"))?.is_none());
        assert!(store::try_lock(&root.path().join("Kit.lock"))?.is_some());
        assert_eq!(stats.wait_ms, 0);
        drop(batch);
        let Next::Wait(busy) = queue.claim(&mut hits, &mut stats)? else {
            panic!("expected to wait for Leaf")
        };
        assert_eq!(busy, BTreeSet::from(["Leaf"]));
        assert!(store::try_lock(&root.path().join("Kit.lock"))?.is_some());
        // Simulate a vanished writer. Both remaining modules must be claimed
        // together on the following pass, without reclaiming Base.
        drop(owner);
        queue.wait(busy, &mut stats)?;
        let Next::Build(batch) = queue.claim(&mut hits, &mut stats)? else {
            panic!("expected ready work")
        };
        assert_eq!(names(&batch), ["Kit", "Leaf"]);
        assert_eq!(batch.blockers, 0);
        assert!(queue.pending.is_empty() && hits.is_empty());
        assert_eq!(stats.contended, BTreeSet::from(["Leaf".to_owned()]));
        Ok(())
    }

    #[test]
    fn smaller_split_drops_all_claims_and_only_defers_once() -> Result<()> {
        let root = tempfile::tempdir()?;
        let recipes = ["A", "B", "Kit", "UI", "Extra"].map(recipe);
        let products = [
            product("Kit", &["A", "Kit"]),
            product("UI", &["B", "UI"]),
            product("Extra", &["Extra"]),
        ];
        let mut queue = queue(root.path(), &recipes, &products);
        let mut hits = Vec::new();
        let mut stats = Stats::default();
        let first = store::lock(&root.path().join("A.lock"))?;
        let last = store::lock(&root.path().join("B.lock"))?;
        let Next::Wait(busy) = queue.claim(&mut hits, &mut stats)? else {
            panic!("a second launch for just Extra would be wasteful")
        };
        assert!(stats.coalesced && stats.batches.is_empty());
        assert_eq!(queue.pending.len(), 5);
        for name in ["Extra", "Kit", "UI"] {
            assert!(store::try_lock(&root.path().join(format!("{name}.lock")))?.is_some());
        }
        // Even if another producer wins the released key we cannot
        // postpone ready work a second time.
        drop(last);
        queue.wait(busy, &mut stats)?;
        let again = store::lock(&root.path().join("B.lock"))?;
        let Next::Build(batch) = queue.claim(&mut hits, &mut stats)? else {
            panic!("expected ready work after a wakeup")
        };
        assert_eq!(names(&batch), ["Extra"]);
        assert_eq!(batch.blockers, 2);
        drop((batch, first, again));
        let Next::Build(batch) = queue.claim(&mut hits, &mut stats)? else {
            panic!("expected to reclaim both failed producers")
        };
        assert_eq!(names(&batch), ["A", "B", "Kit", "UI"]);
        Ok(())
    }

    #[test]
    fn already_owned_dependents_do_not_justify_a_delay() -> Result<()> {
        let root = tempfile::tempdir()?;
        let recipes = ["A", "B", "Kit", "UI", "Extra"].map(recipe);
        let products = [
            product("Kit", &["A", "Kit"]),
            product("UI", &["B", "UI"]),
            product("Extra", &["Extra"]),
        ];
        let mut queue = queue(root.path(), &recipes, &products);
        let mut stats = Stats::default();
        let _first = store::lock(&root.path().join("A.lock"))?;
        let _last = store::lock(&root.path().join("B.lock"))?;
        let _kit = store::lock(&root.path().join("Kit.lock"))?;
        let Next::Build(batch) = queue.claim(&mut vec![], &mut stats)? else {
            panic!("only UI needs another batch, so start Extra now")
        };
        assert_eq!(names(&batch), ["Extra"]);
        assert!(!stats.coalesced);
        Ok(())
    }

    #[test]
    fn later_key_can_become_ready_while_the_first_stays_busy() -> Result<()> {
        let root = tempfile::tempdir()?;
        let recipes = ["A", "Z"].map(recipe);
        let products = [product("A", &["A"]), product("Z", &["Z"])];
        let mut queue = queue(root.path(), &recipes, &products);
        let mut hits = Vec::new();
        let mut stats = Stats::default();
        let first = store::lock(&root.path().join("A.lock"))?;
        let last = store::lock(&root.path().join("Z.lock"))?;
        let Next::Wait(busy) = queue.claim(&mut hits, &mut stats)? else {
            panic!("expected both keys to be busy")
        };
        assert_eq!(busy, BTreeSet::from(["A", "Z"]));
        drop(last);
        queue.wait(busy, &mut stats)?;
        let Next::Build(batch) = queue.claim(&mut hits, &mut stats)? else {
            panic!("expected Z to be ready")
        };
        assert_eq!(names(&batch), ["Z"]);
        assert!(store::try_lock(&root.path().join("A.lock"))?.is_none());
        drop(first);
        Ok(())
    }

    #[test]
    fn rechecks_new_publications_and_reclaims_changed_bytes() -> Result<()> {
        let root = tempfile::tempdir()?;
        let recipes = ["Good", "Broken"].map(recipe);
        let products = [product("Both", &["Good", "Broken"])];
        let mut queue = queue(root.path(), &recipes, &products);
        let mut hits = Vec::new();
        let mut stats = Stats::default();
        for r in &recipes {
            let entry = root.path().join(&r.module);
            let slice = entry.join("slice");
            fs::create_dir_all(&slice)?;
            fs::write(slice.join("library"), "complete")?;
            let record = serde_json::json!({
                "environment": "test", "recipe": r, "digest": store::digest(&slice)?
            });
            fs::write(entry.join("record.json"), serde_json::to_vec(&record)?)?;
        }
        fs::write(root.path().join("Broken/slice/library"), "modified")?;
        let Next::Build(batch) = queue.claim(&mut hits, &mut stats)? else {
            panic!("expected ready work")
        };
        assert_eq!(names(&batch), ["Broken"]);
        assert_eq!(stats.reused, ["Good"]);
        assert_eq!(stats.joined, ["Good"]);
        assert_eq!(hits.len(), 1);
        assert!(queue.pending.is_empty());
        Ok(())
    }

    #[test]
    fn invalid_lock_is_an_error_and_drops_prior_claims() -> Result<()> {
        let root = tempfile::tempdir()?;
        let recipes = ["A", "B"].map(recipe);
        let products = [product("A", &["A"]), product("B", &["B"])];
        let mut queue = queue(root.path(), &recipes, &products);
        fs::create_dir(root.path().join("B.lock"))?;
        assert!(queue.claim(&mut Vec::new(), &mut Stats::default()).is_err());
        assert!(store::try_lock(&root.path().join("A.lock"))?.is_some());
        Ok(())
    }
}
