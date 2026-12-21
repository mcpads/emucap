use super::*;

pub(super) fn required_str<'a>(params: &'a Value, name: &str) -> BridgeResult<&'a str> {
    params
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| Pcsx2BridgeError::BadParams(format!("{name} must be a string")))
}

pub(super) fn optional_num(params: &Value, name: &str) -> BridgeResult<Option<u64>> {
    match params.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => number.as_u64().map(Some).ok_or_else(|| {
            Pcsx2BridgeError::BadParams(format!("{name} must be a non-negative integer"))
        }),
        Some(Value::String(raw)) => crate::numparse::parse_num_str(raw)
            .map(Some)
            .map_err(|error| Pcsx2BridgeError::BadParams(format!("{name}: {error}"))),
        Some(_) => Err(Pcsx2BridgeError::BadParams(format!(
            "{name} must be an integer or hexadecimal string"
        ))),
    }
}

pub(super) fn required_num(params: &Value, name: &str) -> BridgeResult<u64> {
    optional_num(params, name)?
        .ok_or_else(|| Pcsx2BridgeError::BadParams(format!("{name} is required")))
}

pub(super) fn required_num_alias(params: &Value, names: &[&str]) -> BridgeResult<u64> {
    for name in names {
        if let Some(value) = optional_num(params, name)? {
            return Ok(value);
        }
    }
    Err(Pcsx2BridgeError::BadParams(format!(
        "{} is required",
        names.join(" or ")
    )))
}

pub(super) fn routed_ee_address(params: &Value, length: u64) -> BridgeResult<u32> {
    match params.get("memory_type").and_then(Value::as_str) {
        Some("ee") => {}
        Some(other) => {
            return Err(Pcsx2BridgeError::BadParams(format!(
                "unsupported memory_type `{other}`; valid: ee"
            )))
        }
        None => {
            return Err(Pcsx2BridgeError::BadParams(
                "memory_type is required".into(),
            ))
        }
    }
    let address = required_num_alias(params, &["address", "start"])?;
    let end = address
        .checked_add(length)
        .ok_or_else(|| Pcsx2BridgeError::BadParams("EE memory range overflow".into()))?;
    if end > PCSX2_EE_RAM_SIZE {
        return Err(Pcsx2BridgeError::BadParams(format!(
            "EE memory range [{address:#x}, {end:#x}) exceeds [0, {PCSX2_EE_RAM_SIZE:#x})"
        )));
    }
    u32::try_from(address).map_err(|_| Pcsx2BridgeError::BadParams("EE address exceeds u32".into()))
}

pub(super) fn read_u32_exact(payload: &[u8]) -> BridgeResult<u32> {
    if payload.len() != 4 {
        return Err(Pcsx2BridgeError::Protocol(format!(
            "expected a four-byte PINE reply, got {} bytes",
            payload.len()
        )));
    }
    Ok(u32::from_le_bytes(
        payload.try_into().expect("four-byte slice"),
    ))
}
