// Run the pinned NES core in a private process and change real devices through its public settings API.
#include "Shared/SettingTypes.h"

extern "C" {
void InitDll();
void InitializeEmu(const char*, void*, void*, bool, bool, bool, bool);
void SetNesConfig(NesConfig);
void SetDebugConfig(DebugConfig);
bool LoadRom(char*, char*);
int LoadScript(const char*, const char*, const char*, int);
void GetScriptLog(int, char*, uint32_t);
void Stop();
void Release();
}

int main(int argc, char** argv)
{
	if(argc != 4) return 2;
	InitDll();
	InitializeEmu(argv[1], nullptr, nullptr, false, true, true, true);
	DebugConfig debug{};
	debug.ScriptAllowIoOsAccess = true;
	SetDebugConfig(debug);
	NesConfig cfg{};
	cfg.AutoConfigureInput = false;
	cfg.Port1.Type = ControllerType::NesController;
	cfg.Port2.Type = ControllerType::None;
	cfg.ExpPort.Type = ControllerType::None;
	for(auto& p : cfg.Port1SubPorts) p.Type = ControllerType::NesController;
	for(auto& p : cfg.ExpPortSubPorts) p.Type = ControllerType::NesController;
	SetNesConfig(cfg);
	if(!LoadRom(argv[2], nullptr)) return 3;
	std::ifstream file(argv[3]);
	std::stringstream source;
	source << file.rdbuf();
	const int script = LoadScript("topology", argv[3], source.str().c_str(), -1);
	struct DeviceCase { ControllerType first, second, expansion; };
	using C = ControllerType;
	const DeviceCase cases[] = {
		{C::NesController, C::None, C::None},
		{C::FamicomController, C::None, C::None},
		{C::FourScore, C::None, C::None},
		{C::FamicomController, C::FamicomControllerP2, C::None},
		{C::NesController, C::None, C::TwoPlayerAdapter},
		{C::NesController, C::NesController, C::None},
		{C::NesController, C::None, C::FourPlayerAdapter},
		{C::NesController, C::None, C::None},
	};
	int result = 0;
	for(size_t i=0; i<sizeof(cases)/sizeof(*cases); ++i) {
		cfg.Port1.Type = cases[i].first;
		cfg.Port2.Type = cases[i].second;
		cfg.ExpPort.Type = cases[i].expansion;
		SetNesConfig(cfg);
		auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(10);
		std::string marker = "passed case " + std::to_string(i+1);
		char log[16384]{};
		for(;;) {
			GetScriptLog(script, log, sizeof(log));
			if(std::string(log).find(marker) != std::string::npos) break;
			if(std::chrono::steady_clock::now() >= deadline) { std::cerr << log << std::endl; result = 4; break; }
			std::this_thread::sleep_for(std::chrono::milliseconds(5));
		}
		if(result) break;
		auto start = std::string(log).find(marker);
		std::cout << std::string(log).substr(start, std::string(log).find('\n', start)-start) << std::endl;
	}
	Stop();
	Release();
	return result;
}
