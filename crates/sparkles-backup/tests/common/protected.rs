//! A real S3 client and a mock bucket shared by both operator interfaces.
use sparkles::outbound::{OutboundPolicy, Resolver};
use sparkles_backup::{
    CreateOptions, ObjectLock, ObjectLockMode, ProtectedVersions, Source, layout,
};

include!("s3.rs");

pub struct Fixture {
    pub home: tempfile::TempDir,
    pub config: String,
    state: Arc<Mutex<Backend>>,
}

impl Fixture {
    pub async fn create() -> Self {
        let (home, repo, state) = open(S3WritePolicy {
            storage_class: None,
            object_lock: Some(ObjectLock {
                mode: ObjectLockMode::Compliance,
                retention_days: 5,
                legal_hold: true,
            }),
        })
        .await;
        let db = home.path().join("original");
        sparkles::Dataset::open(&db)
            .unwrap()
            .update("INSERT DATA { <urn:good> <urn:p> 7 }")
            .unwrap();
        repo.create(
            Source::from_closed_dir(&db).unwrap(),
            &CreateOptions {
                name: "good".into(),
                dataset_name: "wiki".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let config = format!(
            r#"version = 1
[repositories.test]
type = "s3"
bucket = "bucket"
prefix = "test-lane"
region = "us-east-1"
endpoint = "{}"
allow_http = true
credentials = {{ source = "file", path = "{}" }}
"#,
            repo.config().endpoint.as_ref().unwrap(),
            home.path().join("credentials.json").display()
        );
        Self {
            home,
            config,
            state,
        }
    }

    pub fn shadow(&self, inventory: &serde_json::Value) -> Vec<String> {
        let pins: ProtectedVersions = serde_json::from_value(inventory.clone()).unwrap();
        let keys = [
            layout::manifest_key(&pins.name),
            layout::blob_key(pins.blobs.keys().next().unwrap()),
        ];
        let mut backend = self.state.lock().unwrap();
        for key in &keys {
            let path = format!("{ROOT}/{key}");
            let object = backend.objects.get_mut(&path).unwrap();
            let old = object.clone();
            object.version = "shadow".into();
            object.data = b"untrusted".to_vec();
            backend.old.insert(path, old);
        }
        keys.iter().map(ToString::to_string).collect()
    }
}
