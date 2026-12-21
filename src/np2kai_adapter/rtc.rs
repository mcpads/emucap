use super::*;
use std::ffi::OsStr;

pub(super) fn requested(
    mode: Option<&OsStr>,
    controlled: bool,
    launch: Option<&str>,
) -> Np2kaiResult<bool> {
    match mode {
        None => Ok(false),
        Some(s) if s.is_empty() => Ok(false),
        Some(s) if s == "fixed" && controlled && launch.is_some() => Ok(true),
        _ => Err(Np2kaiError::BadParams(
            "fixed RTC requires a managed controlled launch".into(),
        )),
    }
}

fn fields(api: &CoreApi) -> Np2kaiResult<[u32; 11]> {
    let rtc = api
        .fixed_rtc
        .ok_or_else(|| Np2kaiError::Core("fixed RTC ABI unavailable".into()))?;
    let mut values = [0; 11];
    if unsafe { (rtc.status)(values.as_mut_ptr(), 11) } != 1 || values[0] != 1 {
        return Err(Np2kaiError::Core(
            "fixed RTC mode not active in the guest core".into(),
        ));
    }
    Ok(values)
}

pub(super) fn configure(api: &CoreApi) -> Np2kaiResult<()> {
    if api.record.is_none() {
        return Err(Np2kaiError::Core(
            "fixed RTC recording ABI unavailable".into(),
        ));
    }
    let rtc = api
        .fixed_rtc
        .ok_or_else(|| Np2kaiError::Core("fixed RTC ABI unavailable".into()))?;
    if unsafe { (rtc.configure)() } != 1 || fields(api)? != [1, 0, 2000, 1, 6, 1, 0, 0, 0, 0, 0] {
        return Err(Np2kaiError::Core(
            "native fixed RTC did not acknowledge the cold seed".into(),
        ));
    }
    Ok(())
}

pub(super) fn readback(api: &CoreApi) -> Np2kaiResult<Value> {
    let [_, initialized, year, month, weekday, day, hour, minute, second, millisecond, fraction] =
        fields(api)?;
    Ok(
        json!({"profile":crate::launch::np2kai::REPEATABLE_PROFILE_ID,
        "conditions_sha256":crate::launch::np2kai::REPEATABLE_CONDITIONS_SHA256,
        "initialized": initialized==1,"year":year,"month":month,"weekday":weekday,"day":day,
        "hour":hour,"minute":minute,"second":second,"millisecond":millisecond,"phase_564":fraction}),
    )
}
