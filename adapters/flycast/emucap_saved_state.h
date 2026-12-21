// Included in the native control owner; all accesses run on the interpreter thread.
namespace sh4_save {
constexpr size_t Limit = 64 * 1024 * 1024;
constexpr char Pending[] = "DSHPND01", Final[] = "DCSHSA01";

bool available() {
	return !emucap_aica_interpreter_selected() && g_fixed_boot_rtc_observed && recording_available() && !runtime_generation().empty() &&
		runtime_generation().rfind("launch-", 0) == 0;
}

void require_park() {
	if (!available() || !g_frozen || !g_save_park_valid || !g_recording_at_vblank ||
		g_pre_dispatch_park || !g_park_kind || g_step_id >= 0 || !g_bps.empty() ||
		g_watch_enabled || g_input_override.engaged() || !sh4_sched_is_scheduled(vblank_schid))
		throw std::runtime_error("requires an untouched managed interpreter VBlank and original media");
}

Json identity() {
	const auto host = recording_host();
	return {{"system","dreamcast"},{"cpu","sh4"},
		{"content_sha256",launch_recording().at("content").at("sha256")},
		{"binary_sha256",host.at("binary_sha256")},{"patchset_sha256",host.at("patchset_sha256")},
		{"firmware_manifest_sha256",host.at("firmware_manifest_sha256")}};
}

void check_media(long id) {
	const auto start = monotonic_ms();
	auto last = start;
	if (!flycast_recording::file_matches(settings.content.path, launch_recording().at("content"), [&] {
		auto now = monotonic_ms();
		if (g_fd < 0 || now - start >= 120000) throw std::runtime_error("media validation timed out");
		if (now - last >= 300) { reply_working(id); last = now; }
	})) throw std::runtime_error("staged media hash changed");
}

void validate_raw(const std::vector<u8>& raw) {
	u32 unit, memory;
	if (raw.size() < 32 || !emucap_state_parse(raw, unit, memory) ||
		emucap_state_get(raw.data()+24,4) != 854 || emucap_state_get(raw.data()+28,4) != 0x1000000)
		throw std::runtime_error("expected the pinned Dreamcast 16 MiB EMUCAPFC state format");
}

std::vector<u8> parse(const std::vector<u8>& bytes, bool final, Json& marker) {
	const auto n = emucap_state_get(bytes.data()+8,4);
	if (!n || n > 8192 || bytes.size() > Limit || n+12+32 > bytes.size())
		throw std::runtime_error("invalid marked state length");
	marker = Json::parse(bytes.begin()+12,bytes.begin()+12+n);
	const auto host = identity();
	if (marker.size() != (final ? 16u : 14u))
		throw std::runtime_error("unexpected marked state fields");
	for (auto it = host.begin(); it != host.end(); ++it)
		if (marker.at(it.key()) != it.value()) throw std::runtime_error("marked runtime/media mismatch");
	const auto origin = marker.at("source_launch_id").get<std::string>();
	if (origin.rfind("launch-",0) != 0 || origin.size() > 96 ||
		!marker.at("opening_tick").is_number_unsigned() || !marker.at("saved_frame").is_number_unsigned() ||
		marker.at("saved_frame") == UINT64_MAX || marker.at("source_park") != g_park_kind)
		throw std::runtime_error("marked source or receiving VBlank continuation mismatch");
	std::vector<u8> raw(bytes.begin()+12+n, bytes.end());
	validate_raw(raw);
    const auto offset = marker.at("maple_queue_offset").get<uint64_t>();
    if (offset < 32 || offset > raw.size() - 4 ||
        marker.at("maple_queue_count") != emucap_state_get(raw.data() + offset, 4))
        throw std::runtime_error("marked Maple queue count differs from the raw state");
	if (marker.at("state_bytes") != raw.size() ||
		marker.at("state_sha256") != flycast_recording::sha256(raw.data(),raw.size()))
		throw std::runtime_error("marked raw state hash or size mismatch");
	if (final) {
		const auto cells = marker.at("first_cells_le").get<std::string>();
		if (!marker.at("first_tick").is_number_unsigned() ||
			marker.at("first_tick").get<uint64_t>() < marker.at("opening_tick").get<uint64_t>() ||
			cells.size() != 576 || cells.find_first_not_of("0123456789abcdef") != std::string::npos ||
			cells.substr(16,8) != "00000000")
			throw std::runtime_error("invalid marked first dispatch");
	}
	return raw;
}

void publish(const std::string& name, const char* magic, const Json& marker, const std::vector<u8>& raw) {
	const auto meta = marker.dump();
	const std::filesystem::path target = std::filesystem::u8path(name);
	if (!target.is_absolute() || name.find('\0') != std::string::npos || meta.size()>8192 ||
		12+meta.size()+raw.size()>Limit) throw std::runtime_error("invalid marked state output");
	const auto scratch = target.parent_path() / ("." + target.filename().u8string() +
		".emucap-" + std::to_string(monotonic_ns()));
	if (!std::filesystem::create_directory(scratch)) throw std::runtime_error("could not create marker scratch");
	std::error_code ec;
	try {
		std::vector<u8> envelope(12);
		std::copy_n(magic,8,envelope.begin());
		emucap_state_put(envelope.data()+8,meta.size(),4);
		envelope.insert(envelope.end(),meta.begin(),meta.end());
		envelope.insert(envelope.end(),raw.begin(),raw.end());
		EmucapAtomicFile::write((scratch/"state").u8string(),envelope.data(),envelope.size());
		std::filesystem::create_hard_link(scratch/"state",target);
	} catch (...) {
		std::filesystem::remove(scratch/"state",ec);
		std::filesystem::remove(scratch,ec);
		throw;
	}
	std::filesystem::remove(scratch/"state",ec);
	std::filesystem::remove(scratch,ec);
}

void mark(long id, const Json& params) {
	require_park();
	check_media(id);
	auto marker = identity();
	marker["source_launch_id"] = runtime_generation();
	marker["saved_frame"] = g_frame;
	marker["opening_tick"] = Sh4Interpreter::Instance->instructionClock();
	marker["source_park"] = g_park_kind;
	const auto ordinal = g_emucap_dispatch_ordinal;
	const auto raw = snapshot_bytes(true);
	validate_raw(raw);
	require_park();
	if (g_frame != marker["saved_frame"] || ordinal != g_emucap_dispatch_ordinal ||
		Sh4Interpreter::Instance->instructionClock() != marker["opening_tick"])
		throw std::runtime_error("serializer advanced the marked boundary");
	marker["maple_queue_offset"] = emucap_maple_save_offset;
    marker["maple_queue_count"] = mapleDmaOut.size();
    if (emucap_maple_save_offset > raw.size() - 4 ||
        mapleDmaOut.size() != emucap_state_get(raw.data() + emucap_maple_save_offset, 4))
        throw std::runtime_error("serializer Maple queue position mismatch");
	marker["state_bytes"] = raw.size();
	marker["state_sha256"] = flycast_recording::sha256(raw.data(),raw.size());
	publish(params.at("path"),Pending,marker,raw);
	g_issued_save_marker = true;
	reply_ok(id,Json({{"status","saved"},{"path",params.at("path")},{"saved_frame",g_frame},
		{"source_park",g_park_kind},{"opening_tick",marker["opening_tick"]}}).dump());
}

void restore(const std::vector<u8>& raw, const Json& marker) {
	bool replacing = false;
	try {
		restore_bytes(raw,true,replacing);
        if (marker.at("maple_queue_offset") != emucap_maple_load_offset ||
            marker.at("maple_queue_count") != mapleDmaOut.size())
            throw std::runtime_error("marked queue offset or count differs from the actual restored device");
		if (g_emucap_dispatch_ordinal || marker.at("opening_tick") != Sh4Interpreter::Instance->instructionClock())
			throw std::runtime_error("restored SH-4 opening clock or ordinal mismatch");
		g_frame = marker.at("saved_frame").get<uint64_t>();
		g_observed_frame.store(g_frame, std::memory_order_relaxed);
		{ std::lock_guard<std::mutex> lk(g_fb_mtx); g_fb_fresh=false; }
	} catch (const std::exception& e) {
		if (replacing) {
			g_renderer_unverified = true;
			g_frozen = true;
			remember_active_native_failure("marked_state",e.what());
		}
		throw;
	}
}

void calibrate(long id,const Json& params) {
	require_park();
	if (g_issued_save_marker) throw std::runtime_error("use a separate disposable calibration launch");
	check_media(id);
	const auto path = params.at("path").get<std::string>();
	auto data = std::make_unique<Calibration>();
	data->output = params.at("output_path").get<std::string>();
	if (std::filesystem::exists(std::filesystem::u8path(data->output)))
		throw std::runtime_error("calibration output already exists");
	const auto pending = emucap_state_read(path.c_str(),Pending);
	data->raw = parse(pending,false,data->marker);
	if (data->marker.at("source_launch_id") == runtime_generation())
		throw std::runtime_error("use an independent calibration launch");
	restore(data->raw,data->marker);
	g_restored_field.digest=data->marker.at("state_sha256");
	g_restored_field.bytes=data->raw.size();
	g_restored_field.start_tick=data->marker.at("opening_tick");
	g_restored_field.start_frame=g_frame;
	g_restored_field.epoch=g_clock_epoch;
	g_emucap_dispatch_enabled=true;
	g_calibration=std::move(data);
	start_advance(id,1);
}

void complete_calibration() {
	auto data=std::move(g_calibration);
	const auto id=g_boundary_reply_id;
	const auto& field=g_restored_field;
	try {
		if (id < 0 || !field.closed || !field.has_first || field.first.ordinal ||
			field.first.slot_kind || field.first.tick < field.start_tick || field.first.tick > field.end_tick)
			throw std::runtime_error("no first ordinary dispatch at a complete calibrated VBlank");
		data->marker["first_tick"]=field.first.tick;
		data->marker["first_cells_le"]=field.first.cells_le();
		publish(data->output,Final,data->marker,data->raw);
		g_boundary_reply=Json({{"status","calibrated"},{"path",data->output},
			{"saved_frame",field.start_frame},{"first_tick",field.first.tick},{"final_frame",g_frame}}).dump();
	} catch (const std::exception& e) {
		g_boundary_reply_id=-1;
		g_boundary_reply.clear();
		reply_err(id,"bad_state",e.what());
	}
}
} // namespace sh4_save
