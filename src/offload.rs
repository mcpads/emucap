use serde_json::Value;
use std::path::Path;

/// 큰 결과를 caller-authorized 경로로 빼고 요약을 반환한다(context 위생).
/// MCP 요청 경로에는 이 ambient-path API 대신 [`offload_result_to_slot`]을 사용한다.
#[deprecated(note = "use offload_result_to_slot for untrusted or MCP-selected destinations")]
pub fn offload_result(value: &Value, path: &Path) -> Result<Value, String> {
    let json = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    crate::path_safety::atomic_write_file(path, json.as_bytes()).map_err(|e| e.to_string())?;
    Ok(summary(value, path, json.len()))
}

/// 큰 결과를 사전 승인된 새 파일로 빼고 요약을 반환한다(context 위생).
/// MCP 핸들러가 adapter/ledger 작업 전에 export slot을 취득해야 한다.
pub fn offload_result_to_slot(
    value: &Value,
    slot: &crate::mcp_files::McpExportSlot,
) -> Result<Value, String> {
    let json = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    slot.publish_new(json.as_bytes())
        .map_err(|e| e.to_string())?;
    Ok(summary(value, slot.path(), json.len()))
}

fn summary(value: &Value, path: &Path, bytes: usize) -> Value {
    let mut summary = serde_json::json!({
        "output_path": path.display().to_string(),
        "bytes": bytes,
        "offloaded": true,
    });
    // value 자체가 배열이거나, object의 첫 배열 필드를 미리보기(count + head=첫3)로.
    let arr = value.as_array().or_else(|| {
        value
            .as_object()
            .and_then(|o| o.values().find_map(Value::as_array))
    });
    if let Some(a) = arr {
        if let Some(obj) = summary.as_object_mut() {
            obj.insert("count".into(), serde_json::json!(a.len()));
            obj.insert(
                "head".into(),
                serde_json::json!(a.iter().take(3).collect::<Vec<_>>()),
            );
        }
    }
    summary
}

#[cfg(test)]
#[path = "offload_tests.rs"]
mod tests;
