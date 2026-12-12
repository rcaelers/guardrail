use std::sync::{LazyLock, OnceLock};

use aws_lc_rs::encoding::{AsDer, PublicKeyX509Der};
use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
use surrealdb::Surreal;
use surrealdb::engine::any::Any;
use tracing_subscriber::EnvFilter;

pub struct TestKeyPair {
    pub public_key: String,
    pub private_key: String,
}

impl TestKeyPair {
    pub fn generate() -> Self {
        let pair = Ed25519KeyPair::generate().expect("Failed to generate test signing key");
        let public = AsDer::<PublicKeyX509Der>::as_der(pair.public_key())
            .expect("Failed to encode test public key");
        let private = pair
            .to_pkcs8v1()
            .expect("Failed to encode test private key");
        Self {
            public_key: pem::encode(&pem::Pem::new("PUBLIC KEY", public.as_ref())),
            private_key: pem::encode(&pem::Pem::new("PRIVATE KEY", private.as_ref())),
        }
    }
}

pub static TEST_KEYS: LazyLock<TestKeyPair> = LazyLock::new(TestKeyPair::generate);

pub struct TestSetup;

impl TestSetup {
    pub fn init() {
        static INIT: OnceLock<()> = OnceLock::new();

        INIT.get_or_init(|| {
            tracing::info!("Initializing test environment...");
            Self::init_logging();
        });
    }

    fn init_logging() {
        tracing_subscriber::fmt()
            .with_env_filter(EnvFilter::from_default_env())
            .with_target(true)
            .with_level(true)
            .try_init()
            .ok();
    }

    /// Create an in-memory SurrealDB instance with schema applied.
    /// Each call creates a fresh, isolated database.
    pub async fn create_db() -> Surreal<Any> {
        Self::init();

        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("Failed to connect to in-memory SurrealDB");

        db.use_ns("test")
            .use_db("test")
            .await
            .expect("Failed to select namespace/database");

        // Apply schema
        let schema = include_str!("../../../../database/schema/guardrail.surql");
        db.query(schema)
            .await
            .and_then(|result| result.check())
            .expect("Failed to apply SurrealDB schema");

        // Define the JWT-based record access method (mirrors init_guardrail_db)
        db.query(format!(
            r#"DEFINE ACCESS OVERWRITE guardrail_api ON DATABASE TYPE RECORD
                WITH JWT ALGORITHM EDDSA KEY '{public_key}'
                AUTHENTICATE {{
                    IF $auth.id {{
                        RETURN $auth.id;
                    }};
                    IF $token.user_id {{
                        RETURN type::record('users', $token.user_id);
                    }};
                    IF $token.username {{
                        RETURN type::record('users', $token.username);
                    }};
                }}
                DURATION FOR SESSION 1h"#,
            public_key = TEST_KEYS.public_key,
        ))
        .await
        .and_then(|result| result.check())
        .expect("Failed to define JWT access method");

        db
    }
}
