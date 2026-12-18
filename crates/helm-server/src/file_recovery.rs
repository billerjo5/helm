use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct MoveRequest {
    relative_path: String,
    expected_updated_at: String,
}

pub(super) async fn move_file(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<MoveRequest>,
) -> ApiResult<MediaFile> {
    if req.relative_path.is_empty()
        || req.relative_path.contains('\\')
        || req.relative_path.split('/').any(|part| {
            part.is_empty()
                || part.trim() != part
                || part.starts_with('.')
                || part.len() > 255
                || part.chars().any(char::is_control)
        })
    {
        return Err(ApiError::bad_request(
            "Use normal, non-hidden names relative to the source root",
        ));
    }
    Ok(Json(
        state
            .workers
            .move_library_file(&id, &req.expected_updated_at, Path::new(&req.relative_path))
            .await?,
    ))
}

pub(super) async fn download(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Response, ApiError> {
    let _lease = state.workers.acquire_file_lease(&id).await?;
    let file = state
        .db
        .get_file(&id)
        .await?
        .ok_or_else(|| ApiError::not_found("File not found"))?;
    if file.quarantined_path.is_some() || file.intake.is_some() {
        return Err(ApiError::conflict(
            "Source is quarantined or awaiting intake",
        ));
    }
    let lib = state
        .db
        .get_library(&file.library_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Library not found"))?;
    let roots = lib
        .source_paths
        .into_iter()
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    let path = PathBuf::from(&file.abs_path);
    let handle = tokio::task::spawn_blocking(move || helm_media::open_indexed_media(&path, &roots))
        .await
        .map_err(anyhow::Error::from)?
        .map_err(ApiError::conflict)?;
    let meta = handle.metadata()?;
    let modified_ms = meta
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    if meta.len() as i64 != file.size_bytes || modified_ms != file.mtime_ms {
        return Err(ApiError::conflict(
            "Indexed source changed. Rescan before downloading.",
        ));
    }
    let name: String = file
        .file_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || " .-_".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    let stream = tokio_util::io::ReaderStream::new(fs::File::from_std(handle));
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            ),
            (header::CONTENT_LENGTH, meta.len().to_string()),
            (header::CACHE_CONTROL, "private, no-store".to_owned()),
        ],
        axum::body::Body::from_stream(stream),
    )
        .into_response())
}
