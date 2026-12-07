use super::*;
use redb::{Database, ReadableDatabase, ReadableTable};
use rong::{
    FromJSObject, HostError, IntoJSIteratorExt, JSContext, JSDate, JSFunc, JSObject, JSResult,
    JSValue, JsonToJSValue, function::Optional, js_class, js_method,
};
use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

#[derive(FromJSObject, Default)]
/// Optional storage limits in bytes.
pub struct StorageOptionsInput {
    /// Maximum UTF-8 key size.
    #[js_name = "maxKeySize"]
    max_key_size: Option<u32>,
    /// Maximum serialized value size.
    #[js_name = "maxValueSize"]
    max_value_size: Option<u32>,
    /// Maximum total user-data size.
    #[js_name = "maxDataSize"]
    max_data_size: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct StorageOptions {
    pub max_key_size: Option<u32>,
    pub max_value_size: Option<u32>,
    pub max_data_size: Option<u32>,
}

impl From<StorageOptionsInput> for StorageOptions {
    fn from(input: StorageOptionsInput) -> Self {
        Self {
            max_key_size: input.max_key_size,
            max_value_size: input.max_value_size,
            max_data_size: input.max_data_size,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct StorageConfig {
    max_key_size: usize,
    max_value_size: usize,
    max_user_data_size: usize,
}

impl StorageConfig {
    fn from_options(options: StorageOptions) -> JSResult<Self> {
        Ok(Self {
            max_key_size: Self::validate_limit(
                "maxKeySize",
                options.max_key_size,
                DEFAULT_MAX_KEY_SIZE,
            )?,
            max_value_size: Self::validate_limit(
                "maxValueSize",
                options.max_value_size,
                DEFAULT_MAX_VALUE_SIZE,
            )?,
            max_user_data_size: Self::validate_limit(
                "maxDataSize",
                options.max_data_size,
                DEFAULT_MAX_USER_DATA_SIZE,
            )?,
        })
    }

    fn validate_limit(field: &str, value: Option<u32>, default_value: usize) -> JSResult<usize> {
        let value = value.map(|v| v as usize).unwrap_or(default_value);
        if value == 0 {
            return Err(HostError::new(
                rong::error::E_INVALID_ARG,
                format!("{field} must be greater than 0"),
            )
            .with_name("TypeError")
            .into());
        }
        Ok(value)
    }

    fn limit_size_u32(&self) -> u32 {
        self.max_user_data_size.min(u32::MAX as usize) as u32
    }
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            max_key_size: DEFAULT_MAX_KEY_SIZE,
            max_value_size: DEFAULT_MAX_VALUE_SIZE,
            max_user_data_size: DEFAULT_MAX_USER_DATA_SIZE,
        }
    }
}

/// The `reason` of a storage I/O failure caused by a full device, so a host can
/// make room and retry instead of reporting a broken store.
pub const STORAGE_FULL: &str = "storage_full";

fn storage_io_error(context: &str, error: impl Into<redb::Error>) -> HostError {
    let error: redb::Error = error.into();
    let full = matches!(&error, redb::Error::Io(io) if is_storage_full(io));
    let host = HostError::new(rong::error::E_IO, format!("{context}: {error}"));
    if full {
        host.with_reason(STORAGE_FULL)
    } else {
        host
    }
}

/// A write of zero bytes is how a local file reports a device that filled mid-write.
fn is_storage_full(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::StorageFull
            | std::io::ErrorKind::QuotaExceeded
            | std::io::ErrorKind::WriteZero
    )
}

fn create_database(path: &Path) -> Result<Database, redb::DatabaseError> {
    Database::create(path)
}

type Opener = Rc<dyn Fn(&Path) -> Result<Database, redb::DatabaseError>>;

enum Db {
    Open(Database),
    /// Dropped after an I/O failure: redb refuses every later write (`PreviousIo`)
    /// until the file is reopened, which the next operation does.
    Failed,
    Closed,
}

#[js_class]
pub struct Storage {
    db: Rc<RefCell<Db>>,
    db_path: PathBuf,
    open: Opener,
    config: StorageConfig,
}

impl Storage {
    /// Create a new `Storage` instance at the given path with custom options.
    ///
    /// This is the primary Rust-side API for creating `Storage` instances,
    /// used by both the JS constructor and environments that inject
    /// pre-configured instances via a platform namespace.
    ///
    /// Pass `StorageOptions::default()` for default limits.
    pub fn new<P: Into<PathBuf>>(path: P, options: StorageOptions) -> JSResult<Self> {
        Self::open_with_path(path.into(), options)
    }

    fn open_with_path(path: PathBuf, options: StorageOptions) -> JSResult<Self> {
        Self::open_with(path, options, Rc::new(create_database))
    }

    fn open_with(path: PathBuf, options: StorageOptions, open: Opener) -> JSResult<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                storage_io_error(&format!("Failed to create directory {parent:?}"), e)
            })?;
        }

        let db = open(&path)
            .map_err(|e| storage_io_error(&format!("Failed to open database at {path:?}"), e))?;

        Self::ensure_storage_table(&db)?;

        let config = StorageConfig::from_options(options)?;

        Ok(Self {
            db: Rc::new(RefCell::new(Db::Open(db))),
            db_path: path,
            open,
            config,
        })
    }

    /// Close the underlying database for this Storage instance.
    ///
    /// This will drop the shared Database handle for all clones that share
    /// the same internal Rc. After calling close, any subsequent operation
    /// on this Storage (or its clones) will fail with a TypeError.
    pub fn close(&self) {
        *self.db.borrow_mut() = Db::Closed;
    }

    fn with_db<F, T>(&self, f: F) -> JSResult<T>
    where
        F: FnOnce(&Database) -> JSResult<T>,
    {
        self.reopen_if_failed()?;
        let result = {
            let state = self.db.borrow();
            let Db::Open(db) = &*state else {
                return Err(HostError::new(
                    rong::error::E_INVALID_STATE,
                    "Storage database is closed",
                )
                .with_name("TypeError")
                .into());
            };
            f(db)
        };
        if let Err(error) = &result
            && error.is_code(rong::error::E_IO)
        {
            // Reopen on the next operation, once the host had a chance to make room.
            // Any I/O error does, poisoning or not: a clean handle just closes, and
            // the cost is one header write on the next call.
            *self.db.borrow_mut() = Db::Failed;
        }
        result
    }

    fn reopen_if_failed(&self) -> JSResult<()> {
        let mut state = self.db.borrow_mut();
        if !matches!(*state, Db::Failed) {
            return Ok(());
        }
        let db = (self.open)(&self.db_path)
            .map_err(|e| storage_io_error("Failed to reopen database", e))?;
        *state = Db::Open(db);
        Ok(())
    }

    fn ensure_storage_table(db: &Database) -> JSResult<()> {
        let write_txn = db
            .begin_write()
            .map_err(|e| storage_io_error("Failed to begin write transaction", e))?;

        {
            // This will create the table if it doesn't exist, or do nothing if it does
            write_txn
                .open_table(STORAGE_TABLE)
                .map_err(|e| storage_io_error("Failed to create/open storage table", e))?;
        }

        write_txn
            .commit()
            .map_err(|e| storage_io_error("Failed to commit table creation", e))?;

        Ok(())
    }
}

/// Persistent key/value storage backed by a local database.
#[js_class]
impl Storage {
    #[js_method(constructor)]
    fn js_new(path: String, options: Optional<StorageOptionsInput>) -> JSResult<Self> {
        let opts = options.0.map(StorageOptions::from).unwrap_or_default();
        Self::new(PathBuf::from(path), opts)
    }

    /// Set a key-value pair in storage
    #[js_method]
    async fn set(&self, key: String, value: JSValue) -> JSResult<()> {
        let cfg = &self.config;

        // Validate key size
        if key.len() > cfg.max_key_size {
            return Err(HostError::new(
                rong::error::E_OUT_OF_RANGE,
                format!(
                    "Key size exceeds maximum limit of {} bytes",
                    cfg.max_key_size
                ),
            )
            .with_name("RangeError")
            .into());
        }

        // Convert value to JSON string to preserve type information
        let value_str = if value.is_string() {
            // For strings, store as JSON string to preserve type
            let s: String = value.clone().to_rust().map_err(|_| {
                HostError::new(rong::error::E_INVALID_ARG, "Failed to convert string value")
                    .with_name("TypeError")
            })?;
            serde_json::to_string(&s).map_err(|e| {
                HostError::new(
                    rong::error::E_INTERNAL,
                    format!("Failed to serialize string: {}", e),
                )
            })?
        } else if value.is_number() {
            // First get as f64 to avoid truncation issues
            let f: f64 = value.clone().to_rust().map_err(|_| {
                HostError::new(rong::error::E_INVALID_ARG, "Failed to convert number value")
                    .with_name("TypeError")
            })?;

            if !f.is_finite() {
                let encoded = if f.is_nan() {
                    "NaN"
                } else if f.is_sign_positive() {
                    "Infinity"
                } else {
                    "-Infinity"
                };
                serde_json::to_string(&serde_json::json!({
                    "__type": "Number",
                    "value": encoded,
                }))
                .map_err(|e| {
                    HostError::new(
                        rong::error::E_INTERNAL,
                        format!("Failed to serialize non-finite number: {}", e),
                    )
                })?
            } else if f.fract() == 0.0 {
                // It's an integer, try to fit in appropriate integer type
                if f >= i32::MIN as f64 && f <= i32::MAX as f64 {
                    // Fits in i32
                    serde_json::to_string(&(f as i32)).map_err(|e| {
                        HostError::new(
                            rong::error::E_INTERNAL,
                            format!("Failed to serialize i32: {}", e),
                        )
                    })?
                } else if f >= 0.0 && f <= u32::MAX as f64 {
                    // Fits in u32
                    serde_json::to_string(&(f as u32)).map_err(|e| {
                        HostError::new(
                            rong::error::E_INTERNAL,
                            format!("Failed to serialize u32: {}", e),
                        )
                    })?
                } else {
                    // Large integer, store as f64
                    serde_json::to_string(&f).map_err(|e| {
                        HostError::new(
                            rong::error::E_INTERNAL,
                            format!("Failed to serialize large integer as f64: {}", e),
                        )
                    })?
                }
            } else {
                // It's a floating point number
                serde_json::to_string(&f).map_err(|e| {
                    HostError::new(
                        rong::error::E_INTERNAL,
                        format!("Failed to serialize f64: {}", e),
                    )
                })?
            }
        } else if value.is_bigint() {
            let bigint = value.to_string_coerced().map_err(|_| {
                HostError::new(rong::error::E_INVALID_ARG, "Invalid bigint value")
                    .with_name("TypeError")
            })?;
            serde_json::to_string(&serde_json::json!({
                "__type": "BigInt",
                "value": bigint,
            }))
            .map_err(|e| {
                HostError::new(
                    rong::error::E_INTERNAL,
                    format!("Failed to serialize bigint: {}", e),
                )
            })?
        } else if value.is_boolean() {
            let b: bool = value.clone().to_rust().map_err(|_| {
                HostError::new(
                    rong::error::E_INVALID_ARG,
                    "Failed to convert boolean value",
                )
                .with_name("TypeError")
            })?;
            serde_json::to_string(&b).map_err(|e| {
                HostError::new(
                    rong::error::E_INTERNAL,
                    format!("Failed to serialize boolean: {}", e),
                )
            })?
        } else if value.is_null() {
            "null".to_string()
        } else if value.is_undefined() {
            return Err(HostError::new(
                rong::error::E_INVALID_ARG,
                "Cannot store undefined values",
            )
            .with_name("TypeError")
            .into());
        } else if let Ok(date) = value.clone().to_rust::<JSDate>() {
            // Handle Date objects by storing timestamp with type marker
            let timestamp = date.get_time().map_err(|e| {
                HostError::new(
                    rong::error::E_INVALID_ARG,
                    format!("Failed to get Date timestamp: {}", e),
                )
                .with_name("TypeError")
            })?;
            serde_json::to_string(&serde_json::json!({
                "__type": "Date",
                "timestamp": timestamp
            }))
            .map_err(|e| {
                HostError::new(
                    rong::error::E_INTERNAL,
                    format!("Failed to serialize Date: {}", e),
                )
            })?
        } else if let Ok(obj) = value.clone().to_rust::<JSObject>() {
            // Handle objects by converting to JSON string
            obj.to_json_string().map_err(|e| {
                HostError::new(
                    rong::error::E_INVALID_ARG,
                    format!("Failed to stringify object: {}", e),
                )
                .with_name("TypeError")
            })?
        } else if let Ok(s) = value.to_string_coerced() {
            // Fallback: convert to string
            serde_json::to_string(&s).map_err(|e| {
                HostError::new(
                    rong::error::E_INTERNAL,
                    format!("Failed to serialize fallback string: {}", e),
                )
            })?
        } else {
            return Err(HostError::new(
                rong::error::E_INVALID_ARG,
                "Value cannot be converted to a storable type",
            )
            .with_name("TypeError")
            .into());
        };

        // Validate value size
        if value_str.len() > cfg.max_value_size {
            return Err(HostError::new(
                rong::error::E_OUT_OF_RANGE,
                format!(
                    "Value size exceeds maximum limit of {} bytes",
                    cfg.max_value_size
                ),
            )
            .with_name("RangeError")
            .into());
        }

        self.with_db(|db| {
            // Check total storage size before adding new data
            let read_txn = db.begin_read().map_err(|e| {
                storage_io_error("Failed to begin read transaction", e)
            })?;

            let table = read_txn
                .open_table(STORAGE_TABLE)
                .map_err(|e| {
                    storage_io_error("Failed to open table", e)
                })?;

            let mut current_size = 0;
            let mut existing_key_size = 0;

            // Calculate current storage size and check if key already exists
            let iter = table
                .iter()
                .map_err(|e| {
                    storage_io_error("Failed to create iterator", e)
                })?;

            for item in iter {
                let (existing_key, existing_value) = item
                    .map_err(|e| {
                        storage_io_error("Failed to read item", e)
                    })?;

                let key_size = existing_key.value().len();
                let value_size = existing_value.value().len();

                if existing_key.value().as_bytes() == key.as_bytes() {
                    existing_key_size = key_size + value_size;
                }
                current_size += key_size + value_size;
            }

            drop(table);
            drop(read_txn);

            // Calculate new size after this operation
            let new_entry_size = key.len() + value_str.len();
            let new_total_size = current_size - existing_key_size + new_entry_size;

            if new_total_size > cfg.max_user_data_size {
                return Err(HostError::new(rong::error::E_OUT_OF_RANGE, format!(
                    "Storage size would exceed maximum limit of {} bytes (current: {}, new entry: {})",
                    cfg.max_user_data_size,
                    current_size - existing_key_size,
                    new_entry_size
                )).with_name("RangeError").into());
            }

            // Store in database
            let write_txn = db.begin_write().map_err(|e| {
                storage_io_error("Failed to begin write transaction", e)
            })?;

            {
                let mut table = write_txn
                    .open_table(STORAGE_TABLE)
                    .map_err(|e| {
                        storage_io_error("Failed to open table", e)
                    })?;

                table
                    .insert(key.as_str(), value_str.as_bytes())
                    .map_err(|e| {
                        storage_io_error("Failed to insert value", e)
                    })?;
            }

            write_txn.commit().map_err(|e| {
                storage_io_error("Failed to commit transaction", e)
            })?;

            Ok(())
        })
    }

    /// Get a value from storage
    #[js_method]
    async fn get(&self, ctx: JSContext, key: String) -> JSResult<JSValue> {
        self.with_db(|db| {
            let read_txn = db
                .begin_read()
                .map_err(|e| storage_io_error("Failed to begin read transaction", e))?;

            let table = read_txn
                .open_table(STORAGE_TABLE)
                .map_err(|e| storage_io_error("Failed to open table", e))?;

            match table.get(key.as_str()) {
                Ok(Some(value)) => {
                    let value_str = String::from_utf8(value.value().to_vec()).map_err(|e| {
                        HostError::new(
                            rong::error::E_INVALID_DATA,
                            format!("Failed to decode value as UTF-8: {}", e),
                        )
                    })?;

                    // Parse JSON back to appropriate JavaScript type
                    match serde_json::from_str::<serde_json::Value>(&value_str) {
                        Ok(json_value) => {
                            match json_value {
                                serde_json::Value::String(s) => Ok(JSValue::from_rust(&ctx, s)),
                                serde_json::Value::Number(n) => {
                                    // Let JSValue::from handle the intelligent number conversion
                                    if let Some(i) = n.as_i64() {
                                        Ok(JSValue::from_rust(&ctx, i))
                                    } else if let Some(u) = n.as_u64() {
                                        Ok(JSValue::from_rust(&ctx, u))
                                    } else if let Some(f) = n.as_f64() {
                                        Ok(JSValue::from_rust(&ctx, f))
                                    } else {
                                        Ok(JSValue::from_rust(&ctx, value_str))
                                    }
                                }
                                serde_json::Value::Bool(b) => Ok(JSValue::from_rust(&ctx, b)),
                                serde_json::Value::Null => Ok(JSValue::null(&ctx)),
                                serde_json::Value::Object(ref obj) => {
                                    // Check if this is a Date object
                                    match obj.get("__type").and_then(|value| value.as_str()) {
                                        Some("Date") => {
                                            if let Some(timestamp) =
                                                obj.get("timestamp").and_then(|v| v.as_f64())
                                            {
                                                let date = JSDate::new(&ctx, timestamp);
                                                Ok(date.into_js_value())
                                            } else {
                                                Err(HostError::new(
                                                    rong::error::E_INVALID_DATA,
                                                    "Invalid Date object: missing timestamp",
                                                )
                                                .into())
                                            }
                                        }
                                        Some("BigInt") => {
                                            let bigint = obj
                                                .get("value")
                                                .and_then(|value| value.as_str())
                                                .ok_or_else(|| {
                                                    HostError::new(
                                                        rong::error::E_INVALID_DATA,
                                                        "Invalid BigInt object: missing value",
                                                    )
                                                })?;
                                            let constructor: JSFunc = ctx.global().get("BigInt")?;
                                            constructor.call(None, (bigint,))
                                        }
                                        Some("Number") => {
                                            let number = match obj
                                                .get("value")
                                                .and_then(|value| value.as_str())
                                            {
                                                Some("NaN") => f64::NAN,
                                                Some("Infinity") => f64::INFINITY,
                                                Some("-Infinity") => f64::NEG_INFINITY,
                                                _ => {
                                                    return Err(HostError::new(
                                                        rong::error::E_INVALID_DATA,
                                                        "Invalid non-finite Number object",
                                                    )
                                                    .into());
                                                }
                                            };
                                            Ok(JSValue::from_rust(&ctx, number))
                                        }
                                        _ => {
                                            // Regular object, parse using JavaScript's JSON.parse
                                            value_str.as_str().json_to_js_value(&ctx)
                                        }
                                    }
                                }
                                serde_json::Value::Array(_) => {
                                    // For arrays, parse them back using JavaScript's JSON.parse
                                    value_str.as_str().json_to_js_value(&ctx)
                                }
                            }
                        }
                        Err(_) => {
                            // If not valid JSON, return as string
                            Ok(JSValue::from_rust(&ctx, value_str))
                        }
                    }
                }
                Ok(None) => Ok(JSValue::undefined(&ctx)),
                Err(e) => Err(storage_io_error("Failed to get value", e).into()),
            }
        })
    }

    /// Return whether an exact key exists without reading its value.
    #[js_method]
    async fn has(&self, key: String) -> JSResult<bool> {
        self.with_db(|db| {
            let read_txn = db
                .begin_read()
                .map_err(|e| storage_io_error("Failed to begin read transaction", e))?;

            let table = read_txn
                .open_table(STORAGE_TABLE)
                .map_err(|e| storage_io_error("Failed to open table", e))?;

            match table.get(key.as_str()) {
                Ok(Some(_)) => Ok(true),
                Ok(None) => Ok(false),
                Err(e) => Err(storage_io_error("Failed to check key", e).into()),
            }
        })
    }

    /// Delete a key from storage
    #[js_method]
    async fn delete(&self, key: String) -> JSResult<()> {
        self.with_db(|db| {
            let write_txn = db
                .begin_write()
                .map_err(|e| storage_io_error("Failed to begin write transaction", e))?;

            {
                let mut table = write_txn
                    .open_table(STORAGE_TABLE)
                    .map_err(|e| storage_io_error("Failed to open table", e))?;

                table
                    .remove(key.as_str())
                    .map_err(|e| storage_io_error("Failed to remove key", e))?;
            }

            write_txn
                .commit()
                .map_err(|e| storage_io_error("Failed to commit transaction", e))?;

            Ok(())
        })
    }

    /// Clear all data from storage
    #[js_method]
    async fn clear(&self) -> JSResult<()> {
        self.with_db(|db| {
            let write_txn = db
                .begin_write()
                .map_err(|e| storage_io_error("Failed to begin write transaction", e))?;

            {
                let mut table = write_txn
                    .open_table(STORAGE_TABLE)
                    .map_err(|e| storage_io_error("Failed to open table", e))?;

                // Remove all entries
                let keys: Vec<String> = table
                    .iter()
                    .map_err(|e| storage_io_error("Failed to iterate table", e))?
                    .map(|item| {
                        item.map(|(key, _)| key.value().to_string())
                            .map_err(|e| storage_io_error("Failed to read key", e))
                    })
                    .collect::<Result<Vec<_>, _>>()?;

                for key in keys {
                    table
                        .remove(key.as_str())
                        .map_err(|e| storage_io_error("Failed to remove key", e))?;
                }
            }

            write_txn
                .commit()
                .map_err(|e| storage_io_error("Failed to commit transaction", e))?;

            Ok(())
        })
    }

    /// Storage list function that returns an iterator
    #[js_method(ts_return = "IterableIterator<string>")]
    async fn list(&self, ctx: JSContext, prefix: Optional<String>) -> JSResult<JSValue> {
        self.with_db(|db| {
            let read_txn = db
                .begin_read()
                .map_err(|e| storage_io_error("Failed to begin read transaction", e))?;

            let table = read_txn
                .open_table(STORAGE_TABLE)
                .map_err(|e| storage_io_error("Failed to open table", e))?;

            let iter = table
                .iter()
                .map_err(|e| storage_io_error("Failed to create iterator", e))?;

            let mut keys = Vec::new();
            for item in iter {
                let (key, _) = item.map_err(|e| storage_io_error("Failed to read item", e))?;
                let key_str = key.value().to_string();

                // Apply prefix filter if provided
                if let Some(ref prefix_str) = prefix.0 {
                    if key_str.starts_with(prefix_str) {
                        keys.push(key_str);
                    }
                } else {
                    keys.push(key_str);
                }
            }

            // Convert to JS iterator and then to JSValue
            let iter = keys.to_js_iter(&ctx)?;
            Ok(JSValue::from_rust(&ctx, iter))
        })
    }

    /// Storage info function
    #[js_method]
    async fn info(&self) -> JSResult<StorageInfo> {
        self.with_db(|db| {
            let read_txn = db
                .begin_read()
                .map_err(|e| storage_io_error("Failed to begin read transaction", e))?;

            let table = read_txn
                .open_table(STORAGE_TABLE)
                .map_err(|e| storage_io_error("Failed to open table", e))?;

            let mut current_size = 0;
            let mut key_count = 0;
            let iter = table
                .iter()
                .map_err(|e| storage_io_error("Failed to create iterator", e))?;

            for item in iter {
                let (key, value) = item.map_err(|e| storage_io_error("Failed to read item", e))?;

                current_size += key.value().len() + value.value().len();
                key_count += 1;
            }

            Ok(StorageInfo {
                current_size: current_size as u32,
                limit_size: self.config.limit_size_u32(),
                key_count: key_count as u32,
            })
        })
    }
}

#[cfg(test)]
mod storage_error_tests {
    use super::*;
    use redb::StorageBackend;
    use std::io;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn reason(error: &rong::RongJSError) -> Option<&str> {
        error.as_host_error().and_then(HostError::reason)
    }

    #[test]
    fn a_full_device_is_named_and_other_failures_are_not() {
        let mut full = vec![
            io::Error::from(io::ErrorKind::StorageFull),
            io::Error::from(io::ErrorKind::QuotaExceeded),
            io::Error::from(io::ErrorKind::WriteZero),
        ];
        // ENOSPC
        #[cfg(unix)]
        full.push(io::Error::from_raw_os_error(28));
        // ERROR_HANDLE_DISK_FULL, ERROR_DISK_FULL
        #[cfg(windows)]
        full.extend([
            io::Error::from_raw_os_error(39),
            io::Error::from_raw_os_error(112),
        ]);
        for error in full {
            let error = storage_io_error("Failed to commit transaction", error);
            assert_eq!(error.reason(), Some(STORAGE_FULL));
        }
        let error = storage_io_error(
            "Failed to commit transaction",
            io::Error::from(io::ErrorKind::PermissionDenied),
        );
        assert_eq!(error.reason(), None);
    }

    /// A file store that fails every write while `full` is set, like a full device.
    #[derive(Debug)]
    struct FillableBackend {
        inner: redb::backends::FileBackend,
        full: Arc<AtomicBool>,
    }

    impl FillableBackend {
        fn check(&self) -> Result<(), io::Error> {
            if self.full.load(Ordering::SeqCst) {
                Err(io::Error::from(io::ErrorKind::StorageFull))
            } else {
                Ok(())
            }
        }
    }

    impl StorageBackend for FillableBackend {
        fn len(&self) -> Result<u64, io::Error> {
            self.inner.len()
        }
        fn read(&self, offset: u64, out: &mut [u8]) -> Result<(), io::Error> {
            self.inner.read(offset, out)
        }
        fn set_len(&self, len: u64) -> Result<(), io::Error> {
            self.check()?;
            self.inner.set_len(len)
        }
        fn sync_data(&self) -> Result<(), io::Error> {
            self.check()?;
            self.inner.sync_data()
        }
        fn write(&self, offset: u64, data: &[u8]) -> Result<(), io::Error> {
            self.check()?;
            self.inner.write(offset, data)
        }
        fn close(&self) -> Result<(), io::Error> {
            self.inner.close()
        }
    }

    struct Fixture {
        storage: Storage,
        full: Arc<AtomicBool>,
        dir: PathBuf,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("rong-storage-full-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            let full = Arc::new(AtomicBool::new(false));
            let flag = full.clone();
            let open: Opener = Rc::new(move |path| {
                let file = fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .open(path)?;
                Database::builder().create_with_backend(FillableBackend {
                    inner: redb::backends::FileBackend::new(file)?,
                    full: flag.clone(),
                })
            });
            let storage =
                Storage::open_with(dir.join("kv.redb"), StorageOptions::default(), open).unwrap();
            Self { storage, full, dir }
        }

        fn fill(&self, full: bool) {
            self.full.store(full, Ordering::SeqCst);
        }

        fn put(&self, key: &str) -> JSResult<()> {
            self.storage.with_db(|db| {
                let txn = db
                    .begin_write()
                    .map_err(|e| storage_io_error("Failed to begin write transaction", e))?;
                {
                    let mut table = txn
                        .open_table(STORAGE_TABLE)
                        .map_err(|e| storage_io_error("Failed to open table", e))?;
                    table
                        .insert(key, b"value".as_slice())
                        .map_err(|e| storage_io_error("Failed to insert value", e))?;
                }
                txn.commit()
                    .map_err(|e| storage_io_error("Failed to commit transaction", e))?;
                Ok(())
            })
        }

        fn keys(&self) -> Vec<String> {
            self.storage
                .with_db(|db| {
                    let txn = db.begin_read().unwrap();
                    let table = txn.open_table(STORAGE_TABLE).unwrap();
                    Ok(table
                        .iter()
                        .unwrap()
                        .map(|item| item.unwrap().0.value().to_string())
                        .collect())
                })
                .unwrap()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.storage.close();
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn a_store_that_hit_a_full_device_works_again_with_its_data_once_there_is_room() {
        let fixture = Fixture::new("set");
        fixture.put("a").unwrap();

        fixture.fill(true);
        let error = fixture.put("b").expect_err("the device is full");
        assert_eq!(reason(&error), Some(STORAGE_FULL));
        // Still full: the reopen itself fails, naming the full device.
        let error = fixture.put("b").expect_err("the device is still full");
        assert_eq!(reason(&error), Some(STORAGE_FULL));
        let message = &error.as_host_error().unwrap().message;
        assert!(
            message.starts_with("Failed to reopen database"),
            "{message}"
        );

        fixture.fill(false);
        fixture
            .put("c")
            .expect("a write succeeds once there is room");
        assert_eq!(fixture.keys(), ["a", "c"]);
    }

    #[test]
    fn delete_and_clear_on_a_full_device_name_it_and_succeed_once_there_is_room() {
        let fixture = Fixture::new("delete");
        fixture.put("a").unwrap();
        fixture.put("b").unwrap();

        fixture.fill(true);
        let error = futures::executor::block_on(fixture.storage.delete("a".to_string()))
            .expect_err("the device is full");
        assert_eq!(reason(&error), Some(STORAGE_FULL));
        fixture.fill(false);
        futures::executor::block_on(fixture.storage.delete("a".to_string())).unwrap();
        assert_eq!(fixture.keys(), ["b"]);

        fixture.fill(true);
        let error =
            futures::executor::block_on(fixture.storage.clear()).expect_err("the device is full");
        assert_eq!(reason(&error), Some(STORAGE_FULL));
        fixture.fill(false);
        futures::executor::block_on(fixture.storage.clear()).unwrap();
        assert!(fixture.keys().is_empty());
    }
}
