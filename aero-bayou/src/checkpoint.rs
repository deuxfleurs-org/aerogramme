use super::*;

pub(crate) async fn list_checkpoints(
    storage: &storage::Store,
    path: &str,
) -> Result<Vec<(Timestamp, String)>> {
    let prefix = format!("{}/checkpoint/", path);

    let checkpoints_res = storage.blob_list(&prefix).await?;

    let mut checkpoints = vec![];
    for object in checkpoints_res {
        let key = object.0;
        if let Some(ckid) = key.strip_prefix(&prefix) {
            if let Ok(ts) = ckid.parse::<Timestamp>() {
                checkpoints.push((ts, key.into()));
            }
        }
    }
    checkpoints.sort_by_key(|(ts, _)| *ts);
    Ok(checkpoints)
}
