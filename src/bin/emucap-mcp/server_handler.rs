use super::*;

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Emucap {
    async fn call_tool(
        &self,
        request: rmcp::model::CallToolRequestParams,
        mut context: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, rmcp::ErrorData> {
        let permit = match self.control_slot.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                return Ok(error_result(
                    "busy",
                    "active_operation: another Control operation is in progress",
                )
                .into())
            }
        };
        context.extensions.insert(request_ownership::Admission::new(
            permit,
            self.connection.register(),
        ));
        let call = rmcp::handler::server::tool::ToolCallContext::new(self, request, context);
        self.tool_router.call(call).await
    }

    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("emucap-mcp", env!("CARGO_PKG_VERSION")))
            .with_instructions(SERVER_INSTRUCTIONS)
    }

    async fn discover(
        &self,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::DiscoverResult, rmcp::ErrorData> {
        Ok(rmcp::model::DiscoverResult::from_server_info(
            self.supported_protocol_versions().into_owned(),
            self.get_info(),
        )
        .with_ttl_ms(STATIC_MCP_METADATA_TTL_MS)
        .with_cache_scope(rmcp::model::CacheScope::Public))
    }

    async fn list_tools(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListToolsResult, rmcp::ErrorData> {
        Ok(
            rmcp::model::ListToolsResult::with_all_items(self.visible_tools())
                .with_ttl_ms(STATIC_MCP_METADATA_TTL_MS)
                .with_cache_scope(rmcp::model::CacheScope::Public),
        )
    }

    fn get_tool(&self, name: &str) -> Option<rmcp::model::Tool> {
        self.tool_router.get(name).cloned()
    }
}

pub(super) fn broker_session_ready(address: &str) -> bool {
    broker_link::probe_session(address, Duration::from_millis(100)).is_ok()
}

pub(super) fn spawn_reaped(
    mut command: std::process::Command,
) -> std::thread::JoinHandle<std::io::Result<()>> {
    std::thread::spawn(move || {
        // A failed exec can reach the parent as a child exit (127) on a
        // translated Linux host. A reaped child is only successful on exit 0.
        let status = command
            .status()
            .inspect_err(|error| eprintln!("broker: could not start helper ({error})"))?;
        if status.success() {
            return Ok(());
        }
        let error = std::io::Error::other(format!("helper exited with {status}"));
        eprintln!("broker: {error}");
        Err(error)
    })
}

pub(super) fn open_link() -> anyhow::Result<SharedLink> {
    let emu_port: u16 = std::env::var("EMUCAP_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(47800);
    let broker_mode = std::env::var("EMUCAP_BROKER")
        .map(|v| v == "1")
        .unwrap_or(false);

    let managed = std::env::var("EMUCAP_BROKER_MANAGED").as_deref() == Ok("1");
    if managed && !broker_mode {
        anyhow::bail!("EMUCAP_BROKER_MANAGED requires EMUCAP_BROKER=1");
    }
    let store = emucap::live::runtime::RuntimeStore::discover()?;
    let link: SharedLink = if broker_mode {
        let sess_port: u16 = std::env::var("EMUCAP_BROKER_SESSION_PORT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(default_session_port(emu_port));
        let sess_addr = format!("127.0.0.1:{sess_port}");
        let name = std::env::var("EMUCAP_NAME").ok();
        let timeout = Duration::from_secs(5);
        let broker = if managed {
            if name.is_some() || emu_port == 0 || sess_port == 0 || emu_port == sess_port {
                anyhow::bail!(
                    "a dedicated broker needs two distinct ports and no EMUCAP_NAME selector"
                );
            }
            broker_link::managed(&sess_addr, emu_port, store.clone(), timeout)?
        } else {
            broker_link::lazy(&sess_addr, name, timeout)
        };
        // broker 없으면 auto-spawn 후 lazy link로 접속을 미룬다.
        // 직접 모드로 폴백하지 않는다 — broker를 선택한 세션은 그 연결 경로만 사용한다.
        if !managed && !broker_session_ready(&sess_addr) {
            if let Ok(exe) = std::env::current_exe() {
                let broker_bin = exe.with_file_name("emucap-broker");
                let command = std::process::Command::new(broker_bin);
                let _ = spawn_reaped(command);
            }
        }
        Arc::new(Mutex::new(continuity::ObservedLink::with_store(
            broker, store,
        )))
    } else {
        // 직접 모드(기본): 지연 바인드로 포트를 즉시 잡지 않아 MCP 핸드셰이크가 항상 성공하고,
        // 다른 인스턴스가 포트를 쥐고 있어도 서버가 죽지 않는다.
        Arc::new(Mutex::new(continuity::ObservedLink::with_store(
            tcp::lazy(&format!("127.0.0.1:{emu_port}"), Duration::from_secs(5))?,
            store,
        )))
    };

    Ok(link)
}
