// Refactored upload handlers using the new service layer
// This file shows the improved structure - handlers should be thin and delegate to services

#[cfg(feature = "cashu")]
use axum::response::IntoResponse;
use axum::{
    body::Body,
    extract::{Request, State},
    http::{header, HeaderMap, StatusCode},
    response::Response,
};
use serde_json::Value;
use tracing::{debug, info, warn};

use crate::constants::X_SHA_256_HEADER;
use crate::error::AppError;
use crate::helpers::{
    extract_content_type, extract_content_type_from_response, extract_expiration,
    get_extension_from_mime, track_upload_stats,
};
use crate::models::AppState;
use crate::services::{auth, authorization, cashu, file_storage, hls, intake, upload};

/// Handle file uploads - REFACTORED VERSION
pub async fn upload_file(
    State(state): State<AppState>,
    headers: HeaderMap,
    req: Request<Body>,
) -> Result<Response, AppError> {
    let authorized =
        authorization::authorize(&headers, &state, authorization::Operation::Upload).await?;

    let declared_sha256 = extract_declared_upload_hash(&headers)?;
    // ponytail: serialize paid uploads; add durable per-upload reservations if throughput matters.
    #[cfg(feature = "cashu")]
    let _paid_capacity = if state.feature_paid_upload {
        Some(state.paid_admission_lock.lock().await)
    } else {
        None
    };
    auth::validate_upload_auth(authorized.event(), declared_sha256)?;

    // Extract content type, extension, and expiration
    let content_type = extract_content_type(&headers);
    let extension = get_extension_from_mime(&content_type);
    let expiration = extract_expiration(&headers)?;
    let declared_size = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(state.max_blob_size_bytes);
    #[cfg(feature = "cashu")]
    if state.feature_paid_upload {
        let store = state.paid_store.as_ref().ok_or_else(|| {
            AppError::ServiceUnavailable("Paid retention is unavailable".to_owned())
        })?;
        for pending in store.unresolved().await? {
            if pending.terms.sha256 != declared_sha256
                && !state.file_index.contains(&pending.terms.sha256).await
            {
                return Err(AppError::ServiceUnavailable(
                    "A paid upload awaits recovery; retry after reconciliation".to_owned(),
                ));
            }
        }
    }
    if !state.file_index.contains(declared_sha256).await {
        file_storage::ensure_storage_capacity(&state, declared_size).await?;
    }

    // Prepare temp file
    file_storage::ensure_temp_dir(&state).await?;
    let temp = file_storage::TempBlob::reserve(&state, "upload", None);

    // Stream to temp file and calculate hash.  The explicit accounting is
    // required even when a transport layer already rejects oversized bodies.
    let body_stream = req.into_body().into_data_stream();
    let (sha256, total_bytes) = upload::stream_to_temp_file(
        body_stream,
        temp.path(),
        intake::size_limit(&state, intake::Intake::ClientUpload),
    )
    .await?;

    ensure_upload_hash_matches(declared_sha256, &sha256)?;
    authorized.bind(&state, declared_sha256).await?;
    file_storage::ensure_not_quarantined(&state, &sha256).await?;

    #[cfg(feature = "cashu")]
    let stored = if state.feature_paid_upload {
        use crate::services::paid_purchase;
        let now = paid_purchase::now();
        let until = paid_purchase::target(&headers, now)?;
        if cashu::extract_cashu_header(&headers).is_none() {
            let (_, amount) = paid_purchase::quote(&state, &sha256, total_bytes, until, now)?;
            if amount == 0 {
                let metadata = state
                    .file_index
                    .get(&sha256)
                    .await
                    .ok_or_else(|| AppError::Conflict("Paid blob is not stored".to_owned()))?;
                let descriptor = state.create_blob_descriptor(&sha256, &metadata);
                return Ok((StatusCode::OK, axum::Json(descriptor)).into_response());
            }
            return Err(paid_purchase::payment_required(&state, amount));
        }
        let token =
            cashu::parse_token(&cashu::extract_cashu_header(&headers).expect("header checked"))?;
        let id = cashu::payment_id(&token)?;
        let stage = state
            .storage
            .root
            .join("paid-pending")
            .join(format!("{id}_{sha256}"));
        file_storage::create_parent_dirs(&stage).await?;
        if !tokio::fs::try_exists(&stage)
            .await
            .map_err(|e| AppError::IoError(e.to_string()))?
        {
            tokio::fs::hard_link(temp.path(), &stage)
                .await
                .map_err(|e| AppError::IoError(format!("Unable to stage paid upload: {e}")))?;
            #[cfg(unix)]
            {
                let directory = stage.parent().expect("staged file has parent").to_owned();
                tokio::task::spawn_blocking(move || std::fs::File::open(directory)?.sync_all())
                    .await
                    .map_err(|e| {
                        AppError::IoError(format!("Unable to sync staging directory: {e}"))
                    })?
                    .map_err(|e| {
                        AppError::IoError(format!("Unable to sync staging directory: {e}"))
                    })?;
            }
        }
        let operation =
            match paid_purchase::purchase(&state, &headers, &sha256, total_bytes, until, false)
                .await
            {
                Ok(operation) => operation,
                Err(error) => {
                    let keep = match state
                        .paid_store
                        .as_ref()
                        .expect("paid store")
                        .operation(&id)
                        .await?
                    {
                        Some(operation) => matches!(
                            operation.state,
                            crate::services::paid_store::OpState::Pending
                                | crate::services::paid_store::OpState::Settled
                        ),
                        None => false,
                    };
                    if !keep {
                        let _ = tokio::fs::remove_file(&stage).await;
                    }
                    return Err(error);
                }
            };
        let stored = upload::finalize_upload(
            &state,
            temp,
            &sha256,
            total_bytes,
            extension.clone(),
            Some(content_type.clone()),
            None,
        )
        .await?;
        file_storage::apply_paid_operation(&state, &operation, paid_purchase::now()).await?;
        tokio::fs::remove_file(&stage)
            .await
            .map_err(|e| AppError::IoError(format!("Unable to remove staged upload: {e}")))?;
        stored
    } else {
        cashu::charge(&state, &headers, cashu::PaidOperation::Upload, total_bytes).await?;
        upload::finalize_upload(
            &state,
            temp,
            &sha256,
            total_bytes,
            extension.clone(),
            Some(content_type.clone()),
            expiration,
        )
        .await?
    };
    #[cfg(not(feature = "cashu"))]
    let stored = {
        cashu::charge(&state, &headers, cashu::PaidOperation::Upload, total_bytes).await?;
        upload::finalize_upload(
            &state,
            temp,
            &sha256,
            total_bytes,
            extension.clone(),
            Some(content_type.clone()),
            expiration,
        )
        .await?
    };

    track_upload_stats(&state);

    let descriptor = state.create_blob_descriptor(&sha256, &stored.metadata);

    let json_body = serde_json::to_string(&descriptor)
        .map_err(|e| AppError::InternalError(format!("Failed to serialize response: {}", e)))?;

    Response::builder()
        .status(if stored.created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        })
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json_body))
        .map_err(|e| AppError::InternalError(format!("Failed to build response: {}", e)))
}

/// Extract the BUD-11 implied hash for `PUT /upload`.
fn extract_declared_upload_hash(headers: &HeaderMap) -> Result<&str, AppError> {
    let sha256 = headers
        .get(X_SHA_256_HEADER)
        .ok_or_else(|| AppError::BadRequest("Missing X-SHA-256 header".to_string()))?
        .to_str()
        .map_err(|_| AppError::BadRequest("X-SHA-256 header must be ASCII".to_string()))?;
    file_storage::validate_sha256_format(sha256)?;
    Ok(sha256)
}

/// Require the streamed bytes to equal the BUD-11 declared upload hash.
fn ensure_upload_hash_matches(
    declared_sha256: &str,
    calculated_sha256: &str,
) -> Result<(), AppError> {
    if declared_sha256 != calculated_sha256 {
        return Err(AppError::Conflict(
            "Uploaded blob does not match X-SHA-256".to_string(),
        ));
    }
    Ok(())
}

/// Handle blob mirroring - REFACTORED VERSION
pub async fn mirror_blob(
    State(state): State<AppState>,
    headers: HeaderMap,
    req: Request<Body>,
) -> Result<Response, AppError> {
    let authorized =
        authorization::authorize(&headers, &state, authorization::Operation::Mirror).await?;
    let auth_event = authorized.event();

    // BUD-11: validate t=upload tag for mirror operations
    auth::validate_t_tag(auth_event, "upload")?;

    // Extract expected SHA-256 from auth event and expiration from headers
    let expected_sha256 = auth::extract_sha256_from_event(auth_event).ok_or_else(|| {
        AppError::Unauthorized("No valid SHA-256 hash found in auth event".to_string())
    })?;
    let expiration = extract_expiration(&headers)?;

    const MAX_MIRROR_JSON_BYTES: usize = 64 * 1024;
    let body_bytes = axum::body::to_bytes(req.into_body(), MAX_MIRROR_JSON_BYTES)
        .await
        .map_err(|_| AppError::PayloadTooLarge("Mirror request body exceeds 64 KiB".to_string()))?;

    let body: Value = serde_json::from_slice(&body_bytes)?;
    let url = body
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| AppError::BadRequest("Missing 'url' field in request body".to_string()))?;

    info!("Starting to mirror blob from URL: {}", url);

    // Fetch from URL (includes redirect-free, address-pinned SSRF protection).
    let response = upload::fetch_from_url(url).await?;
    let content_type = extract_content_type_from_response(response.headers());
    let content_length = response.content_length();
    let max_size_bytes = intake::size_limit(&state, intake::Intake::UpstreamFetch);
    upload::check_size_limit(content_length, max_size_bytes)?;

    // Prepare temp file
    file_storage::ensure_temp_dir(&state).await?;
    let extension = get_extension_from_mime(&content_type);
    let temp = file_storage::TempBlob::reserve(&state, "mirror", extension.as_deref());

    info!("💾 Streaming blob to temp file: {}", temp.path().display());
    // The body is still counted while streaming: Content-Length is only an
    // early rejection signal and cannot enlarge the accepted blob.
    let (calculated_sha256, body_size) =
        upload::stream_response_to_temp_file(response, temp.path(), max_size_bytes).await?;

    // Charge only after hash verification below, so a failed mirror cannot
    // redeem a token and quarantined content is rejected without payment.

    info!(
        "🔐 SHA256 verification: calculated {} vs expected {}",
        calculated_sha256, expected_sha256
    );

    // Validate hash matches
    if calculated_sha256 != expected_sha256 {
        return Err(AppError::Conflict(format!(
            "SHA256 hash mismatch: expected {}, got {}",
            expected_sha256, calculated_sha256
        )));
    }

    file_storage::ensure_not_quarantined(&state, &expected_sha256).await?;
    cashu::charge(&state, &headers, cashu::PaidOperation::Mirror, body_size).await?;

    info!("✅ SHA256 verification passed");

    // Finalize upload and retain the authoritative metadata for the response.
    let stored = upload::finalize_upload(
        &state,
        temp,
        &expected_sha256,
        body_size,
        get_extension_from_mime(&content_type),
        Some(content_type.clone()),
        expiration,
    )
    .await?;

    track_upload_stats(&state);

    // HLS recursive mirror: if this is a playlist, mirror referenced segments in background
    if hls::is_hls_playlist(&content_type) {
        if let Some(origin_base_url) = hls::extract_origin_base_url(url) {
            let references = hls::collect_playlist_references(&state, &expected_sha256).await;
            if references.is_empty() {
                debug!("[HLS] Playlist {expected_sha256} references nothing to mirror");
            } else {
                debug!(
                    "[HLS] Detected playlist with {} references, spawning background mirror from {}",
                    references.len(),
                    origin_base_url
                );
                let state_clone = state.clone();
                let concurrency = state.hls_mirror_concurrency;
                state.spawn_detached(async move {
                    hls::mirror_hls_references(
                        state_clone,
                        origin_base_url,
                        references,
                        concurrency,
                    )
                    .await;
                });
            }
        } else {
            warn!("[HLS] Could not extract origin base URL from: {}", url);
        }
    }

    let descriptor = state.create_blob_descriptor(&expected_sha256, &stored.metadata);

    info!(
        "🎉 Mirror operation completed successfully: {} -> {} ({} bytes)",
        url, expected_sha256, body_size
    );

    let json_body = serde_json::to_string(&descriptor)
        .map_err(|e| AppError::InternalError(format!("Failed to serialize response: {}", e)))?;

    Response::builder()
        .status(if stored.created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        })
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json_body))
        .map_err(|e| AppError::InternalError(format!("Failed to build response: {}", e)))
}

/// Handle one bounded, authenticated chunk of a resumable upload.
pub async fn patch_upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    req: Request<Body>,
) -> Result<Response, AppError> {
    if state.feature_paid_upload {
        return Err(AppError::ServiceUnavailable(
            "Paid retention requires PUT /upload".to_owned(),
        ));
    }
    use crate::constants::{
        DEFAULT_CONTENT_TYPE, UPLOAD_LENGTH_HEADER, UPLOAD_OFFSET_HEADER, UPLOAD_TYPE_HEADER,
        X_SHA_256_HEADER,
    };
    use crate::models::{ChunkInfo, ChunkUploadKey};

    let sha256 = headers
        .get(X_SHA_256_HEADER)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| AppError::BadRequest("Missing X-SHA-256 header".to_string()))?
        .to_owned();
    file_storage::validate_sha256_format(&sha256)?;
    let upload_type = headers
        .get(UPLOAD_TYPE_HEADER)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| AppError::BadRequest("Missing Upload-Type header".to_string()))?
        .to_owned();
    let parse_header = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or_else(|| AppError::BadRequest(format!("Missing or invalid {name} header")))
    };
    let upload_length = parse_header(UPLOAD_LENGTH_HEADER)?;
    let content_length = parse_header(header::CONTENT_LENGTH.as_str())?;
    let upload_offset = parse_header(UPLOAD_OFFSET_HEADER)?;
    if content_length == 0 {
        return Err(AppError::BadRequest(
            "Empty chunks are not accepted".to_string(),
        ));
    }
    if upload_length == 0 || upload_length > state.max_blob_size_bytes {
        return Err(AppError::PayloadTooLarge(
            "Upload-Length exceeds the configured blob limit".to_string(),
        ));
    }
    let max_chunk_size = state.max_chunk_size_bytes;
    if content_length > max_chunk_size {
        return Err(AppError::PayloadTooLarge(
            "Chunk exceeds the configured chunk limit".to_string(),
        ));
    }
    let chunk_end = upload_offset
        .checked_add(content_length)
        .ok_or_else(|| AppError::BadRequest("Upload-Offset overflows".to_string()))?;
    if chunk_end > upload_length {
        return Err(AppError::BadRequest(
            "Chunk exceeds Upload-Length".to_string(),
        ));
    }
    if extract_content_type(&headers) != DEFAULT_CONTENT_TYPE {
        return Err(AppError::BadRequest(
            "Chunk Content-Type must be application/octet-stream".to_string(),
        ));
    }

    let authorized =
        authorization::authorize(&headers, &state, authorization::Operation::ChunkUpload).await?;
    authorized.bind(&state, &sha256).await?;
    file_storage::ensure_not_quarantined(&state, &sha256).await?;
    let owner = *authorized.pubkey();
    let key = ChunkUploadKey {
        pubkey: owner,
        sha256: sha256.clone(),
    };

    let session_params = crate::services::chunk_sessions::SessionParams {
        sha256: sha256.clone(),
        owner,
        upload_type: upload_type.clone(),
        upload_length,
        expiration: extract_expiration(&headers)?,
    };

    // Reserve capacity before writing the body. The ticket is released on
    // every pre-commit error, so failed requests cannot retain empty sessions.
    let reservation = match state.chunk_sessions.reserve(&key).await {
        crate::services::chunk_sessions::Reservation::Granted(ticket) => ticket,
        crate::services::chunk_sessions::Reservation::GlobalLimit
        | crate::services::chunk_sessions::Reservation::PerPubkeyLimit => {
            return Err(AppError::Conflict("Session capacity exhausted".to_string()));
        }
    };

    if let Err(error) = file_storage::ensure_storage_capacity(&state, content_length).await {
        state.chunk_sessions.release(reservation).await;
        return Err(error);
    }
    if let Err(error) = file_storage::ensure_temp_dir(&state).await {
        state.chunk_sessions.release(reservation).await;
        return Err(error);
    }
    let chunk_temp_dir = state.storage.temp.join("chunks");
    if let Err(error) = tokio::fs::create_dir_all(&chunk_temp_dir).await {
        state.chunk_sessions.release(reservation).await;
        return Err(AppError::IoError(format!(
            "Failed to create chunk directory: {error}"
        )));
    }
    let chunk_path = chunk_temp_dir.join(format!(
        "chunk_{}_{}_{}",
        sha256,
        upload_offset,
        uuid::Uuid::new_v4()
    ));

    let (_, written) = match upload::stream_to_temp_file(
        req.into_body().into_data_stream(),
        &chunk_path,
        content_length,
    )
    .await
    {
        Ok(result) => result,
        Err(error) => {
            let _ = tokio::fs::remove_file(&chunk_path).await;
            state.chunk_sessions.release(reservation).await;
            return Err(error);
        }
    };
    if written != content_length {
        let _ = tokio::fs::remove_file(&chunk_path).await;
        state.chunk_sessions.release(reservation).await;
        return Err(AppError::BadRequest(
            "Chunk body does not match Content-Length".to_string(),
        ));
    }

    let chunk_info = ChunkInfo {
        offset: upload_offset,
        length: content_length,
        chunk_path: chunk_path.clone(),
    };
    // The completion decision is atomic with the chunk insertion: exactly one
    // caller observes Commit::Complete, so payment is charged exactly once
    // even when two concurrent requests both carry the final chunk.
    let committed = state
        .chunk_sessions
        .commit(reservation, &session_params, chunk_info)
        .await;

    let upload_data = match committed {
        crate::services::chunk_sessions::Commit::Incomplete => {
            return Response::builder()
                .status(StatusCode::NO_CONTENT)
                .body(Body::empty())
                .map_err(|error| {
                    AppError::InternalError(format!("Failed to build response: {error}"))
                });
        }
        crate::services::chunk_sessions::Commit::Overlap
        | crate::services::chunk_sessions::Commit::ParamMismatch => {
            let _ = tokio::fs::remove_file(&chunk_path).await;
            return Err(AppError::Conflict(
                "Chunk conflicts with an existing session".to_string(),
            ));
        }
        crate::services::chunk_sessions::Commit::Complete(upload_data) => upload_data,
    };

    // Charge on the completion transition. If payment is rejected, restore the
    // prior chunks only when no concurrent request started a replacement
    // session. Otherwise discard the failed upload's files without touching
    // that live reservation.
    if let Err(payment_error) = cashu::charge(
        &state,
        &headers,
        cashu::PaidOperation::Upload,
        upload_length,
    )
    .await
    {
        let mut restored = upload_data.clone();
        restored.chunks.pop();
        if state.chunk_sessions.restore(&key, restored).await {
            let _ = tokio::fs::remove_file(&chunk_path).await;
        } else {
            discard_chunk_files(&upload_data.chunks).await;
        }
        return Err(payment_error);
    }
    if upload_data.chunks.len() == 1 && upload_data.chunks[0].length != upload_length {
        return Response::builder()
            .status(StatusCode::NO_CONTENT)
            .body(Body::empty())
            .map_err(|error| {
                AppError::InternalError(format!("Failed to build response: {error}"))
            });
    }

    // A completed upload was atomically removed from the map before any
    // reconstruction starts, preventing a second finisher from racing it.
    if upload_data
        .chunks
        .iter()
        .map(|chunk| chunk.length)
        .sum::<u64>()
        != upload_length
    {
        return Response::builder()
            .status(StatusCode::NO_CONTENT)
            .body(Body::empty())
            .map_err(|error| {
                AppError::InternalError(format!("Failed to build response: {error}"))
            });
    }
    let descriptor = reconstruct_blob(&state, &upload_data, &sha256).await?;
    track_upload_stats(&state);
    let body = serde_json::to_string(&descriptor).map_err(|error| {
        AppError::InternalError(format!("Failed to serialize response: {error}"))
    })?;
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .map_err(|error| AppError::InternalError(format!("Failed to build response: {error}")))
}

/// Reconstruct a claimed upload exactly once and clean every temporary path on
/// both success and failure.
async fn reconstruct_blob(
    state: &AppState,
    chunk_upload: &crate::models::ChunkUpload,
    expected_sha256: &str,
) -> Result<crate::models::BlobDescriptor, AppError> {
    use sha2::{Digest, Sha256};
    use tokio::fs::File;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut chunks = chunk_upload.chunks.clone();
    chunks.sort_by_key(|chunk| chunk.offset);
    let mut expected_offset = 0u64;
    for chunk in &chunks {
        if chunk.offset != expected_offset {
            discard_chunk_files(&chunks).await;
            return Err(AppError::BadRequest(
                "Chunk coverage has a gap or overlap".to_string(),
            ));
        }
        expected_offset = expected_offset
            .checked_add(chunk.length)
            .ok_or_else(|| AppError::BadRequest("Chunk length overflows".to_string()))?;
    }
    if expected_offset != chunk_upload.upload_length {
        discard_chunk_files(&chunks).await;
        return Err(AppError::BadRequest(
            "Chunks do not cover the declared upload length".to_string(),
        ));
    }

    file_storage::ensure_temp_dir(state).await?;
    let temp = file_storage::TempBlob::reserve(state, "reconstruct", None);
    let result = async {
        let mut target = File::create(temp.path()).await.map_err(|error| {
            AppError::IoError(format!("Failed to create reconstruction file: {error}"))
        })?;
        let mut hasher = Sha256::new();
        let mut total_written = 0u64;
        let mut buffer = vec![0u8; 64 * 1024];

        for chunk in &chunks {
            let mut source = File::open(&chunk.chunk_path).await.map_err(|error| {
                AppError::IoError(format!("Failed to open chunk file: {error}"))
            })?;
            let mut remaining = chunk.length;
            while remaining > 0 {
                let read_len = remaining.min(buffer.len() as u64) as usize;
                let read = source
                    .read(&mut buffer[..read_len])
                    .await
                    .map_err(|error| AppError::IoError(format!("Failed to read chunk: {error}")))?;
                if read == 0 {
                    return Err(AppError::BadRequest(
                        "Chunk file is shorter than declared".to_string(),
                    ));
                }
                target.write_all(&buffer[..read]).await.map_err(|error| {
                    AppError::IoError(format!("Failed to write reconstruction: {error}"))
                })?;
                hasher.update(&buffer[..read]);
                remaining -= read as u64;
                total_written = total_written.checked_add(read as u64).ok_or_else(|| {
                    AppError::BadRequest("Reconstruction size overflows".to_string())
                })?;
            }
            if source.read(&mut buffer[..1]).await.map_err(|error| {
                AppError::IoError(format!("Failed to validate chunk size: {error}"))
            })? != 0
            {
                return Err(AppError::BadRequest(
                    "Chunk file is longer than declared".to_string(),
                ));
            }
        }
        if total_written != chunk_upload.upload_length
            || hex::encode(hasher.finalize()) != expected_sha256
        {
            return Err(AppError::Unauthorized(
                "Reconstructed blob does not match claimed SHA-256".to_string(),
            ));
        }
        target.sync_all().await.map_err(|error| {
            AppError::IoError(format!("Failed to sync reconstruction: {error}"))
        })?;
        drop(target);
        let stored = upload::finalize_upload(
            state,
            temp,
            expected_sha256,
            total_written,
            get_extension_from_mime(&chunk_upload.upload_type),
            Some(chunk_upload.upload_type.clone()),
            chunk_upload.expiration,
        )
        .await?;
        Ok(state.create_blob_descriptor(expected_sha256, &stored.metadata))
    }
    .await;
    discard_chunk_files(&chunks).await;
    result
}

/// Remove the on-disk chunks of a resumable upload.
///
/// Written once: reconstruction discards them on three separate paths, and a
/// missed one leaks a whole blob's worth of chunk files.
async fn discard_chunk_files(chunks: &[crate::models::ChunkInfo]) {
    for chunk in chunks {
        let _ = tokio::fs::remove_file(&chunk.chunk_path).await;
    }
}

#[cfg(test)]
mod tests {
    use axum::http::{HeaderMap, HeaderValue};

    use super::*;

    const TEST_HASH: &str = "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2";

    #[test]
    fn extract_declared_upload_hash_requires_header() {
        let err = extract_declared_upload_hash(&HeaderMap::new()).unwrap_err();
        assert!(matches!(err, AppError::BadRequest(message) if message.contains("Missing")));
    }

    #[test]
    fn extract_declared_upload_hash_requires_lowercase_hex() {
        let mut headers = HeaderMap::new();
        headers.insert(X_SHA_256_HEADER, HeaderValue::from_static("A1B2"));
        let err = extract_declared_upload_hash(&headers).unwrap_err();
        assert!(matches!(err, AppError::BadRequest(message) if message.contains("lowercase")));
    }

    #[test]
    fn extract_declared_upload_hash_accepts_canonical_hash() {
        let mut headers = HeaderMap::new();
        headers.insert(X_SHA_256_HEADER, HeaderValue::from_static(TEST_HASH));
        assert_eq!(extract_declared_upload_hash(&headers).unwrap(), TEST_HASH);
    }

    #[test]
    fn ensure_upload_hash_matches_returns_conflict() {
        let err = ensure_upload_hash_matches(
            TEST_HASH,
            "0000000000000000000000000000000000000000000000000000000000000000",
        )
        .unwrap_err();
        assert!(matches!(err, AppError::Conflict(message) if message.contains("X-SHA-256")));
    }
}
