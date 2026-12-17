/// Key Management System (KMS) Integration
///
/// Provides local key management: AES-GCM keys for encryption and Ed25519
/// keys for signing. Every key belongs to one tenant; another tenant's key
/// reads as not found. The KMS keeps no storage of its own: a caller that
/// needs keys to survive a restart records them and restores them.
use crate::error::{AllSourceError, Result};
use dashmap::{DashMap, mapref::entry::Entry};
use ed25519_dalek::{Signer, SigningKey};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, fmt, sync::Arc};

/// KMS provider type
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum KmsProvider {
    Local,
}

/// KMS configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KmsConfig {
    /// KMS provider
    pub provider: KmsProvider,

    /// Provider-specific configuration
    pub config: HashMap<String, String>,

    /// Enable automatic key rotation
    pub auto_rotate: bool,

    /// Key rotation period in days
    pub rotation_period_days: u32,
}

impl Default for KmsConfig {
    fn default() -> Self {
        Self {
            provider: KmsProvider::Local,
            config: HashMap::new(),
            auto_rotate: true,
            rotation_period_days: 90,
        }
    }
}

/// Key metadata
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyMetadata {
    /// Key ID
    pub key_id: String,

    /// Owning tenant
    pub tenant_id: String,

    /// Key alias/name, unique per tenant
    pub alias: String,

    /// Key purpose
    pub purpose: KeyPurpose,

    /// Key algorithm
    pub algorithm: KeyAlgorithm,

    /// Generated in the KMS or imported from a supplied seed
    pub origin: KeyOrigin,

    /// Ed25519 public key (32 bytes); `None` for symmetric keys
    pub public_key: Option<Vec<u8>>,

    /// Creation timestamp
    pub created_at: chrono::DateTime<chrono::Utc>,

    /// Last rotation timestamp
    pub last_rotated: Option<chrono::DateTime<chrono::Utc>>,

    /// Key status
    pub status: KeyStatus,

    /// Key version
    pub version: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum KeyPurpose {
    DataEncryption,
    JwtSigning,
    ApiKeySigning,
    DatabaseEncryption,
    Custom(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum KeyAlgorithm {
    Aes256Gcm,
    Aes128Gcm,
    ChaCha20Poly1305,
    RsaOaep,
    EcdsaP256,
    Ed25519,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum KeyOrigin {
    Created,
    Imported,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum KeyStatus {
    Active,
    Disabled,
    Rotating,
    Deprecated,
    Destroyed,
}

/// A 32-byte Ed25519 seed. Its `Debug` output never shows the bytes.
#[derive(Clone)]
pub struct SigningSeed([u8; 32]);

impl SigningSeed {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let seed: [u8; 32] = bytes.try_into().map_err(|_| {
            AllSourceError::ValidationError(format!(
                "Ed25519 seed must be 32 bytes, got {}",
                bytes.len()
            ))
        })?;
        Ok(Self(seed))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for SigningSeed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SigningSeed(<redacted>)")
    }
}

/// KMS client trait
#[async_trait::async_trait]
pub trait KmsClient: Send + Sync {
    /// Create a new key for `tenant_id`; an Ed25519 seed comes from the OS RNG
    async fn create_key(
        &self,
        tenant_id: &str,
        alias: String,
        purpose: KeyPurpose,
        algorithm: KeyAlgorithm,
    ) -> Result<KeyMetadata>;

    /// Store a supplied Ed25519 seed as a key of `tenant_id`
    async fn import_key(
        &self,
        tenant_id: &str,
        alias: String,
        purpose: KeyPurpose,
        seed: SigningSeed,
    ) -> Result<KeyMetadata>;

    /// Get key metadata
    async fn get_key(&self, tenant_id: &str, key_id: &str) -> Result<KeyMetadata>;

    /// List the tenant's keys
    async fn list_keys(&self, tenant_id: &str) -> Result<Vec<KeyMetadata>>;

    /// Pure Ed25519 (RFC 8032) signature over `payload`, no prehash
    async fn sign(&self, tenant_id: &str, key_id: &str, payload: &[u8]) -> Result<Vec<u8>>;

    /// The 32-byte Ed25519 public key
    async fn public_key(&self, tenant_id: &str, key_id: &str) -> Result<Vec<u8>>;

    /// Encrypt data using KMS
    async fn encrypt(&self, key_id: &str, plaintext: &[u8]) -> Result<Vec<u8>>;

    /// Decrypt data using KMS
    async fn decrypt(&self, key_id: &str, ciphertext: &[u8]) -> Result<Vec<u8>>;

    /// Rotate key
    async fn rotate_key(&self, key_id: &str) -> Result<KeyMetadata>;

    /// Disable key
    async fn disable_key(&self, tenant_id: &str, key_id: &str) -> Result<()>;

    /// Enable key
    async fn enable_key(&self, tenant_id: &str, key_id: &str) -> Result<()>;

    /// Generate data encryption key (for envelope encryption)
    async fn generate_data_key(&self, key_id: &str) -> Result<(Vec<u8>, Vec<u8>)>;
}

/// Local KMS implementation
pub struct LocalKms {
    keys: Arc<DashMap<String, StoredKey>>,
    /// `(tenant_id, alias)` -> key_id; reserved before a key is inserted
    aliases: Arc<DashMap<(String, String), String>>,
    config: KmsConfig,
}

struct StoredKey {
    metadata: KeyMetadata,
    material: KeyMaterial,
}

enum KeyMaterial {
    Symmetric(Vec<u8>),
    Ed25519(SigningKey),
}

fn key_not_found(key_id: &str) -> AllSourceError {
    AllSourceError::EntityNotFound(format!("Key {key_id} not found"))
}

fn refuse_ed25519(stored: &StoredKey) -> Result<()> {
    if matches!(stored.material, KeyMaterial::Ed25519(_)) {
        return Err(AllSourceError::ValidationError(
            "Ed25519 keys only sign".to_string(),
        ));
    }
    Ok(())
}

fn random_bytes(len: usize) -> Vec<u8> {
    use aes_gcm::aead::{OsRng, rand_core::RngCore};
    let mut bytes = vec![0u8; len];
    RngCore::fill_bytes(&mut OsRng, &mut bytes);
    bytes
}

impl LocalKms {
    pub fn new(config: KmsConfig) -> Self {
        Self {
            keys: Arc::new(DashMap::new()),
            aliases: Arc::new(DashMap::new()),
            config,
        }
    }

    fn insert(
        &self,
        tenant_id: &str,
        alias: String,
        purpose: KeyPurpose,
        algorithm: KeyAlgorithm,
        origin: KeyOrigin,
        material: KeyMaterial,
    ) -> Result<KeyMetadata> {
        let key_id = uuid::Uuid::new_v4().to_string();
        match self.aliases.entry((tenant_id.to_string(), alias.clone())) {
            Entry::Occupied(_) => {
                return Err(AllSourceError::ValidationError(format!(
                    "Key alias {alias} already exists"
                )));
            }
            Entry::Vacant(slot) => {
                slot.insert(key_id.clone());
            }
        }

        let public_key = match &material {
            KeyMaterial::Ed25519(signing) => Some(signing.verifying_key().to_bytes().to_vec()),
            KeyMaterial::Symmetric(_) => None,
        };
        let metadata = KeyMetadata {
            key_id: key_id.clone(),
            tenant_id: tenant_id.to_string(),
            alias,
            purpose,
            algorithm,
            origin,
            public_key,
            created_at: chrono::Utc::now(),
            last_rotated: None,
            status: KeyStatus::Active,
            version: 1,
        };
        self.keys.insert(
            key_id,
            StoredKey {
                metadata: metadata.clone(),
                material,
            },
        );
        Ok(metadata)
    }

    /// Loads an Ed25519 key a caller recorded earlier, under its original
    /// id, alias and origin. Refused when the id or the alias is taken.
    pub fn restore_ed25519(&self, metadata: KeyMetadata, seed: &SigningSeed) -> Result<()> {
        let key_id = metadata.key_id.clone();
        match self
            .aliases
            .entry((metadata.tenant_id.clone(), metadata.alias.clone()))
        {
            Entry::Occupied(_) => {
                return Err(AllSourceError::ValidationError(format!(
                    "Key alias {} already exists",
                    metadata.alias
                )));
            }
            Entry::Vacant(slot) => {
                slot.insert(key_id.clone());
            }
        }
        let signing = SigningKey::from_bytes(seed.as_bytes());
        let metadata = KeyMetadata {
            algorithm: KeyAlgorithm::Ed25519,
            public_key: Some(signing.verifying_key().to_bytes().to_vec()),
            ..metadata
        };
        self.keys.insert(
            key_id,
            StoredKey {
                metadata,
                material: KeyMaterial::Ed25519(signing),
            },
        );
        Ok(())
    }

    fn owned(
        &self,
        tenant_id: &str,
        key_id: &str,
    ) -> Result<dashmap::mapref::one::Ref<'_, String, StoredKey>> {
        self.keys
            .get(key_id)
            .filter(|stored| stored.metadata.tenant_id == tenant_id)
            .ok_or_else(|| key_not_found(key_id))
    }

    fn set_status(&self, tenant_id: &str, key_id: &str, status: KeyStatus) -> Result<()> {
        let mut stored = self
            .keys
            .get_mut(key_id)
            .filter(|stored| stored.metadata.tenant_id == tenant_id)
            .ok_or_else(|| key_not_found(key_id))?;
        stored.metadata.status = status;
        Ok(())
    }

    fn symmetric_key(
        &self,
        key_id: &str,
    ) -> Result<dashmap::mapref::one::Ref<'_, String, StoredKey>> {
        let stored = self.keys.get(key_id).ok_or_else(|| key_not_found(key_id))?;
        refuse_ed25519(&stored)?;
        Ok(stored)
    }
}

#[async_trait::async_trait]
impl KmsClient for LocalKms {
    async fn create_key(
        &self,
        tenant_id: &str,
        alias: String,
        purpose: KeyPurpose,
        algorithm: KeyAlgorithm,
    ) -> Result<KeyMetadata> {
        let material = match algorithm {
            KeyAlgorithm::Aes256Gcm => KeyMaterial::Symmetric(random_bytes(32)),
            KeyAlgorithm::Aes128Gcm => KeyMaterial::Symmetric(random_bytes(16)),
            KeyAlgorithm::Ed25519 => {
                let seed = SigningSeed::from_bytes(&random_bytes(32))?;
                KeyMaterial::Ed25519(SigningKey::from_bytes(seed.as_bytes()))
            }
            _ => {
                return Err(AllSourceError::ValidationError(format!(
                    "Algorithm {algorithm:?} not supported in local KMS"
                )));
            }
        };
        self.insert(
            tenant_id,
            alias,
            purpose,
            algorithm,
            KeyOrigin::Created,
            material,
        )
    }

    async fn import_key(
        &self,
        tenant_id: &str,
        alias: String,
        purpose: KeyPurpose,
        seed: SigningSeed,
    ) -> Result<KeyMetadata> {
        self.insert(
            tenant_id,
            alias,
            purpose,
            KeyAlgorithm::Ed25519,
            KeyOrigin::Imported,
            KeyMaterial::Ed25519(SigningKey::from_bytes(seed.as_bytes())),
        )
    }

    async fn get_key(&self, tenant_id: &str, key_id: &str) -> Result<KeyMetadata> {
        Ok(self.owned(tenant_id, key_id)?.metadata.clone())
    }

    async fn list_keys(&self, tenant_id: &str) -> Result<Vec<KeyMetadata>> {
        Ok(self
            .keys
            .iter()
            .filter(|entry| entry.value().metadata.tenant_id == tenant_id)
            .map(|entry| entry.value().metadata.clone())
            .collect())
    }

    async fn sign(&self, tenant_id: &str, key_id: &str, payload: &[u8]) -> Result<Vec<u8>> {
        let stored = self.owned(tenant_id, key_id)?;
        let KeyMaterial::Ed25519(signing) = &stored.material else {
            return Err(AllSourceError::ValidationError(format!(
                "Key {key_id} is not an Ed25519 key"
            )));
        };
        if stored.metadata.status != KeyStatus::Active {
            return Err(AllSourceError::ValidationError(format!(
                "Key {key_id} is not active"
            )));
        }
        Ok(signing.sign(payload).to_bytes().to_vec())
    }

    async fn public_key(&self, tenant_id: &str, key_id: &str) -> Result<Vec<u8>> {
        let stored = self.owned(tenant_id, key_id)?;
        match &stored.material {
            KeyMaterial::Ed25519(signing) => Ok(signing.verifying_key().to_bytes().to_vec()),
            KeyMaterial::Symmetric(_) => Err(AllSourceError::ValidationError(format!(
                "Key {key_id} is not an Ed25519 key"
            ))),
        }
    }

    async fn encrypt(&self, key_id: &str, plaintext: &[u8]) -> Result<Vec<u8>> {
        use aes_gcm::{Aes256Gcm, KeyInit, Nonce, aead::Aead};

        let stored_key = self.symmetric_key(key_id)?;
        let KeyMaterial::Symmetric(key_material) = &stored_key.material else {
            unreachable!("symmetric_key refuses Ed25519");
        };

        if stored_key.metadata.status != KeyStatus::Active {
            return Err(AllSourceError::ValidationError(
                "Key is not active".to_string(),
            ));
        }

        let cipher = Aes256Gcm::new_from_slice(key_material)
            .map_err(|e| AllSourceError::ValidationError(format!("Invalid key: {e}")))?;

        // Generate nonce
        use aes_gcm::aead::{OsRng, rand_core::RngCore};
        let nonce_bytes = OsRng.next_u64().to_le_bytes();
        let mut nonce_array = [0u8; 12];
        nonce_array[..8].copy_from_slice(&nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_array);

        let ciphertext = cipher
            .encrypt(nonce, plaintext)
            .map_err(|e| AllSourceError::ValidationError(format!("Encryption failed: {e}")))?;

        // Prepend nonce to ciphertext
        let mut result = nonce.to_vec();
        result.extend_from_slice(&ciphertext);

        Ok(result)
    }

    async fn decrypt(&self, key_id: &str, ciphertext_with_nonce: &[u8]) -> Result<Vec<u8>> {
        use aes_gcm::{Aes256Gcm, KeyInit, Nonce, aead::Aead};

        let stored_key = self.symmetric_key(key_id)?;
        let KeyMaterial::Symmetric(key_material) = &stored_key.material else {
            unreachable!("symmetric_key refuses Ed25519");
        };

        if ciphertext_with_nonce.len() < 12 {
            return Err(AllSourceError::ValidationError(
                "Invalid ciphertext".to_string(),
            ));
        }

        let cipher = Aes256Gcm::new_from_slice(key_material)
            .map_err(|e| AllSourceError::ValidationError(format!("Invalid key: {e}")))?;

        // Extract nonce and ciphertext
        let nonce = Nonce::from_slice(&ciphertext_with_nonce[..12]);
        let ciphertext = &ciphertext_with_nonce[12..];

        cipher
            .decrypt(nonce, ciphertext)
            .map_err(|e| AllSourceError::ValidationError(format!("Decryption failed: {e}")))
    }

    async fn rotate_key(&self, key_id: &str) -> Result<KeyMetadata> {
        let mut stored_key = self
            .keys
            .get_mut(key_id)
            .ok_or_else(|| key_not_found(key_id))?;
        refuse_ed25519(&stored_key)?;

        stored_key.material = KeyMaterial::Symmetric(random_bytes(32));
        stored_key.metadata.version += 1;
        stored_key.metadata.last_rotated = Some(chrono::Utc::now());

        Ok(stored_key.metadata.clone())
    }

    async fn disable_key(&self, tenant_id: &str, key_id: &str) -> Result<()> {
        self.set_status(tenant_id, key_id, KeyStatus::Disabled)
    }

    async fn enable_key(&self, tenant_id: &str, key_id: &str) -> Result<()> {
        self.set_status(tenant_id, key_id, KeyStatus::Active)
    }

    async fn generate_data_key(&self, key_id: &str) -> Result<(Vec<u8>, Vec<u8>)> {
        drop(self.symmetric_key(key_id)?);

        // Generate data encryption key
        let dek = random_bytes(32);

        // Encrypt DEK with master key
        let encrypted_dek = self.encrypt(key_id, &dek).await?;

        Ok((dek, encrypted_dek))
    }
}

/// KMS manager for handling multiple providers
pub struct KmsManager {
    client: Arc<dyn KmsClient>,
    config: KmsConfig,
}

impl KmsManager {
    /// Create new KMS manager
    pub fn new(config: KmsConfig) -> Result<Self> {
        let client: Arc<dyn KmsClient> = match config.provider {
            KmsProvider::Local => Arc::new(LocalKms::new(config.clone())),
        };

        Ok(Self { client, config })
    }

    /// Get KMS client
    pub fn client(&self) -> &Arc<dyn KmsClient> {
        &self.client
    }

    /// Encrypt data using envelope encryption
    pub async fn envelope_encrypt(
        &self,
        master_key_id: &str,
        plaintext: &[u8],
    ) -> Result<EnvelopeEncryptedData> {
        // Generate data encryption key
        let (dek, encrypted_dek) = self.client.generate_data_key(master_key_id).await?;

        // Encrypt data with DEK
        use aes_gcm::{Aes256Gcm, KeyInit, Nonce, aead::Aead};

        let cipher = Aes256Gcm::new_from_slice(&dek)
            .map_err(|e| AllSourceError::ValidationError(format!("Invalid key: {e}")))?;

        use aes_gcm::aead::{OsRng, rand_core::RngCore};
        let nonce_bytes = OsRng.next_u64().to_le_bytes();
        let mut nonce_array = [0u8; 12];
        nonce_array[..8].copy_from_slice(&nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_array);

        let ciphertext = cipher
            .encrypt(nonce, plaintext)
            .map_err(|e| AllSourceError::ValidationError(format!("Encryption failed: {e}")))?;

        Ok(EnvelopeEncryptedData {
            ciphertext,
            nonce: nonce.to_vec(),
            encrypted_dek,
            master_key_id: master_key_id.to_string(),
        })
    }

    /// Decrypt data using envelope encryption
    pub async fn envelope_decrypt(&self, encrypted: &EnvelopeEncryptedData) -> Result<Vec<u8>> {
        // Decrypt DEK
        let dek = self
            .client
            .decrypt(&encrypted.master_key_id, &encrypted.encrypted_dek)
            .await?;

        // Decrypt data with DEK
        use aes_gcm::{Aes256Gcm, KeyInit, Nonce, aead::Aead};

        let cipher = Aes256Gcm::new_from_slice(&dek)
            .map_err(|e| AllSourceError::ValidationError(format!("Invalid key: {e}")))?;

        let nonce = Nonce::from_slice(&encrypted.nonce);

        cipher
            .decrypt(nonce, encrypted.ciphertext.as_ref())
            .map_err(|e| AllSourceError::ValidationError(format!("Decryption failed: {e}")))
    }
}

/// Envelope encrypted data structure
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvelopeEncryptedData {
    /// Encrypted data
    pub ciphertext: Vec<u8>,

    /// Nonce/IV
    pub nonce: Vec<u8>,

    /// Encrypted data encryption key
    pub encrypted_dek: Vec<u8>,

    /// Master key ID
    pub master_key_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    const TENANT: &str = "tenant-a";

    #[tokio::test]
    async fn test_local_kms_create_key() {
        let config = KmsConfig::default();
        let kms = LocalKms::new(config);

        let metadata = kms
            .create_key(
                TENANT,
                "test-key".to_string(),
                KeyPurpose::DataEncryption,
                KeyAlgorithm::Aes256Gcm,
            )
            .await
            .unwrap();

        assert_eq!(metadata.alias, "test-key");
        assert_eq!(metadata.status, KeyStatus::Active);
        assert_eq!(metadata.version, 1);
    }

    #[tokio::test]
    async fn test_local_kms_encrypt_decrypt() {
        let config = KmsConfig::default();
        let kms = LocalKms::new(config);

        let key = kms
            .create_key(
                TENANT,
                "test-key".to_string(),
                KeyPurpose::DataEncryption,
                KeyAlgorithm::Aes256Gcm,
            )
            .await
            .unwrap();

        let plaintext = b"sensitive data";
        let ciphertext = kms.encrypt(&key.key_id, plaintext).await.unwrap();
        let decrypted = kms.decrypt(&key.key_id, &ciphertext).await.unwrap();

        assert_eq!(decrypted, plaintext);
    }

    #[tokio::test]
    async fn test_key_rotation() {
        let config = KmsConfig::default();
        let kms = LocalKms::new(config);

        let key = kms
            .create_key(
                TENANT,
                "test-key".to_string(),
                KeyPurpose::DataEncryption,
                KeyAlgorithm::Aes256Gcm,
            )
            .await
            .unwrap();

        let rotated = kms.rotate_key(&key.key_id).await.unwrap();
        assert_eq!(rotated.version, 2);
        assert!(rotated.last_rotated.is_some());
    }

    #[tokio::test]
    async fn test_envelope_encryption() {
        let config = KmsConfig::default();
        let manager = KmsManager::new(config).unwrap();

        // Create master key
        let master_key = manager
            .client()
            .create_key(
                TENANT,
                "master-key".to_string(),
                KeyPurpose::DataEncryption,
                KeyAlgorithm::Aes256Gcm,
            )
            .await
            .unwrap();

        // Encrypt data
        let plaintext = b"sensitive data for envelope encryption";
        let encrypted = manager
            .envelope_encrypt(&master_key.key_id, plaintext)
            .await
            .unwrap();

        // Decrypt data
        let decrypted = manager.envelope_decrypt(&encrypted).await.unwrap();

        assert_eq!(decrypted, plaintext);
    }

    #[tokio::test]
    async fn test_disable_enable_key() {
        let config = KmsConfig::default();
        let kms = LocalKms::new(config);

        let key = kms
            .create_key(
                TENANT,
                "test-key".to_string(),
                KeyPurpose::DataEncryption,
                KeyAlgorithm::Aes256Gcm,
            )
            .await
            .unwrap();

        // Disable key
        kms.disable_key(TENANT, &key.key_id).await.unwrap();
        let metadata = kms.get_key(TENANT, &key.key_id).await.unwrap();
        assert_eq!(metadata.status, KeyStatus::Disabled);

        // Try to encrypt with disabled key (should fail)
        let result = kms.encrypt(&key.key_id, b"test").await;
        assert!(result.is_err());

        // Enable key
        kms.enable_key(TENANT, &key.key_id).await.unwrap();
        let metadata = kms.get_key(TENANT, &key.key_id).await.unwrap();
        assert_eq!(metadata.status, KeyStatus::Active);

        // Should work now
        let result = kms.encrypt(&key.key_id, b"test").await;
        assert!(result.is_ok());
    }
}
