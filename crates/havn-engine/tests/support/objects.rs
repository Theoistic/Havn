//! An object store in a folder, standing in for Havn's own: each write of
//! an object has a file of its own, and what it is told is kept to look at.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use havn_engine::{ObjectStore, StoreRefusal};
use havn_types::Timestamp;
use havn_types::storage::{Access, Headers, Object, Usage};

use super::fresh_dir;

type Shelf = BTreeMap<String, Object>;

#[derive(Debug)]
pub struct FakeStore {
    folder: PathBuf,
    buckets: Mutex<BTreeMap<String, Shelf>>,
    granted: Mutex<Option<Access>>,
    /// The keys to say were used.
    pub used: Mutex<BTreeSet<String>>,
    /// What an app does once the bucket was listed, before an object of it is
    /// read: the bucket, the key, and the text it writes there.
    meanwhile: Mutex<Option<(String, String, String, Timestamp)>>,
    files: AtomicU64,
}

impl FakeStore {
    pub fn new(test: &str) -> Arc<Self> {
        let folder = fresh_dir(&format!("{test}-objects"));
        std::fs::create_dir_all(&folder).unwrap();
        Arc::new(Self {
            folder,
            buckets: Mutex::default(),
            granted: Mutex::default(),
            used: Mutex::default(),
            meanwhile: Mutex::default(),
            files: AtomicU64::new(0),
        })
    }

    /// Who may do what, as it was told last.
    pub fn granted(&self) -> Access {
        self.granted.lock().unwrap().clone().unwrap_or_default()
    }

    /// An app writes `text` as the object `key`.
    pub fn write(&self, bucket: &str, key: &str, text: &str, at: Timestamp) {
        let number = self.files.fetch_add(1, Ordering::SeqCst);
        let object = Object {
            key: key.to_owned(),
            data: format!("{key}.{number}"),
            size: text.len() as u64,
            etag: format!("{text:?}"),
            content_type: Some("text/plain".to_owned()),
            headers: Headers::default(),
            modified: u64::try_from(at.as_millis()).unwrap(),
            metadata: BTreeMap::new(),
        };
        std::fs::write(self.folder.join(&object.data), text).unwrap();
        self.shelf(bucket, |shelf| shelf.insert(key.to_owned(), object));
    }

    /// An app writes over `key` while the bucket is being copied.
    pub fn write_meanwhile(&self, bucket: &str, key: &str, text: &str, at: Timestamp) {
        let write = (bucket.to_owned(), key.to_owned(), text.to_owned(), at);
        *self.meanwhile.lock().unwrap() = Some(write);
    }

    pub fn remove(&self, bucket: &str, key: &str) {
        self.shelf(bucket, |shelf| shelf.remove(key));
    }

    /// What `bucket` holds: each key and its text.
    pub fn holds(&self, bucket: &str) -> BTreeMap<String, String> {
        let objects = self.objects(bucket).unwrap().into_iter();
        let text = |object: &Object| std::fs::read_to_string(self.folder.join(&object.data));
        objects
            .map(|object| (object.key.clone(), text(&object).unwrap()))
            .collect()
    }

    fn shelf<T>(&self, bucket: &str, change: impl FnOnce(&mut Shelf) -> T) -> T {
        change(self.buckets.lock().unwrap().get_mut(bucket).unwrap())
    }
}

impl ObjectStore for FakeStore {
    fn create(&self, bucket: &str) -> Result<(), String> {
        let mut buckets = self.buckets.lock().unwrap();
        buckets.entry(bucket.to_owned()).or_default();
        Ok(())
    }

    fn empty(&self, bucket: &str) -> Result<u64, String> {
        Ok(self.shelf(bucket, std::mem::take).len() as u64)
    }

    fn delete(&self, bucket: &str) -> Result<(), StoreRefusal> {
        let mut buckets = self.buckets.lock().unwrap();
        if buckets.get(bucket).is_some_and(|shelf| !shelf.is_empty()) {
            return Err(StoreRefusal::NotEmpty);
        }
        buckets.remove(bucket);
        Ok(())
    }

    fn objects(&self, bucket: &str) -> Result<Vec<Object>, String> {
        Ok(self.shelf(bucket, |shelf| shelf.values().cloned().collect()))
    }

    fn hold(&self, bucket: &str, key: &str, file: &Path) -> Result<Option<Object>, String> {
        let meanwhile = self.meanwhile.lock().unwrap().take();
        if let Some((bucket, key, text, at)) = meanwhile {
            let replaced = self.shelf(&bucket, |shelf| shelf.get(&key).cloned());
            self.write(&bucket, &key, &text, at);
            // Its old bytes go at once, as in Havn's own store.
            std::fs::remove_file(self.folder.join(replaced.unwrap().data)).unwrap();
        }
        let object = self.shelf(bucket, |shelf| shelf.get(key).cloned());
        if let Some(object) = &object {
            std::fs::copy(self.folder.join(&object.data), file).unwrap();
        }
        Ok(object)
    }

    fn expire(&self, bucket: &str, before: Timestamp) -> Result<u64, String> {
        let before = u64::try_from(before.as_millis()).unwrap();
        Ok(self.shelf(bucket, |shelf| {
            let held = shelf.len();
            shelf.retain(|_, object| object.modified >= before);
            (held - shelf.len()) as u64
        }))
    }

    fn receiving(&self, _bucket: &str) -> Result<PathBuf, String> {
        let number = self.files.fetch_add(1, Ordering::SeqCst);
        Ok(self.folder.join(format!("receiving-{number}")))
    }

    fn put_back(&self, bucket: &str, received: &Path, object: &Object) -> Result<(), String> {
        std::fs::rename(received, self.folder.join(&object.data)).unwrap();
        self.shelf(bucket, |shelf| {
            shelf.insert(object.key.clone(), object.clone())
        });
        Ok(())
    }

    fn grant(&self, access: Access) {
        for bucket in &access.buckets {
            self.create(&bucket.name).unwrap();
        }
        *self.granted.lock().unwrap() = Some(access);
    }

    fn usage(&self) -> BTreeMap<String, Usage> {
        let buckets = self.buckets.lock().unwrap();
        let usage = buckets.iter().map(|(name, shelf)| {
            let usage = Usage {
                objects: shelf.len() as u64,
                bytes: shelf.values().map(|object| object.size).sum(),
            };
            (name.clone(), usage)
        });
        usage.collect()
    }

    fn take_used(&self) -> BTreeSet<String> {
        std::mem::take(&mut self.used.lock().unwrap())
    }
}
