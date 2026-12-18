use std::{
    path::Path,
    sync::{Arc, Mutex},
};

use crate::{
    settings_drafts::{self, CREATE, Drafts, IMPORT, PREVIEW, VALIDATE},
    settings_structure,
    settings_versions::{self, ACTIVATE, AUDIT, RESTORE},
};
use clap::ValueEnum;
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, ListToolsResult,
        PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
    },
    service::RequestContext,
};
use serde_json::{Map, Value, json};

pub const GET_SETTINGS: &str = "get_mes_settings";

#[derive(Clone, Copy, ValueEnum)]
pub enum Site {
    #[value(name = "SITE-A")]
    SiteA,
    #[value(name = "SITE-B")]
    SiteB,
}

impl Site {
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::SiteA => "SITE-A",
            Self::SiteB => "SITE-B",
        }
    }

    pub(crate) fn initial(self) -> Value {
        let (timezone, center, start, end) = match self {
            Self::SiteA => ("America/Vancouver", "MACH-01", "08:00", "16:00"),
            Self::SiteB => ("Asia/Shanghai", "CELL-A", "22:00", "06:00"),
        };
        json!({"ok":true,"site_id":self.id(),"active_version":1,"timezone":timezone,
            "work_centers":[{"work_center":center,"active":true}],
            "shifts":[{"shift_id":"SHIFT-1","work_center":center,"start_local":start,"end_local":end}]})
    }
}

#[derive(Clone)]
pub struct Settings {
    site: Site,
    store: Option<Arc<Mutex<Drafts>>>,
    draft_tools: bool,
    activation_actor: Option<String>,
    audit_tools: bool,
}

impl Settings {
    pub fn new(
        site: Site,
        draft_tools: bool,
        db: Option<&Path>,
        activation_actor: Option<String>,
        audit_tools: bool,
    ) -> anyhow::Result<Self> {
        if let Some(actor) = &activation_actor {
            anyhow::ensure!(
                settings_drafts::identifier(actor),
                "invalid settings activation actor"
            );
        }
        let version_tools = activation_actor.is_some() || audit_tools;
        let store = (draft_tools || db.is_some() || version_tools)
            .then(|| Drafts::open(db, version_tools).map(|store| Arc::new(Mutex::new(store))))
            .transpose()?;
        Ok(Self {
            site,
            store,
            draft_tools,
            activation_actor,
            audit_tools,
        })
    }

    pub(crate) fn site_id(&self) -> &'static str {
        self.site.id()
    }

    pub(crate) fn published_versions(&self) -> anyhow::Result<Vec<i64>> {
        let Some(store) = &self.store else {
            return Ok(vec![1]);
        };
        let store = store
            .lock()
            .map_err(|_| anyhow::anyhow!("settings store lock poisoned"))?;
        settings_versions::versions(&store.db, self.site.id())
    }

    pub(crate) fn published_snapshot(&self, version: i64) -> anyhow::Result<Option<Value>> {
        let Some(store) = &self.store else {
            return Ok((version == 1).then(|| self.site.initial()));
        };
        let store = store
            .lock()
            .map_err(|_| anyhow::anyhow!("settings store lock poisoned"))?;
        let snapshot = settings_versions::version_snapshot(&store.db, self.site.id(), version)?;
        Ok(snapshot.or_else(|| (version == 1).then(|| self.site.initial())))
    }

    pub fn supports(&self, name: &str) -> bool {
        match name {
            GET_SETTINGS => true,
            CREATE | IMPORT | VALIDATE | PREVIEW => self.draft_tools,
            ACTIVATE | RESTORE => self.activation_actor.is_some(),
            AUDIT => self.audit_tools,
            _ => false,
        }
    }

    pub async fn invoke(&self, name: &str, args: Map<String, Value>) -> Value {
        if !self.supports(name) {
            return settings_drafts::error("UNKNOWN_TOOL");
        }
        if name == GET_SETTINGS && !args.is_empty() {
            return settings_drafts::error("INVALID_ARGUMENT");
        }
        let site = self.site;
        let Some(store) = self.store.clone() else {
            return settings_structure::view(site, site.initial())
                .unwrap_or_else(|_| settings_drafts::error("SETTINGS_STORAGE_UNAVAILABLE"));
        };
        let name = name.to_owned();
        let actor = self.activation_actor.clone();
        let result = tokio::task::spawn_blocking(move || {
            let initial = site.initial();
            let mut store = store
                .lock()
                .map_err(|_| anyhow::anyhow!("settings store lock poisoned"))?;
            match name.as_str() {
                GET_SETTINGS => {
                    let snapshot = settings_versions::active(&store.db, site.id(), &initial)?;
                    settings_structure::view(site, snapshot)
                }
                ACTIVATE | RESTORE => settings_versions::change(
                    &mut store.db,
                    &name,
                    args,
                    site,
                    &initial,
                    actor.as_deref().unwrap(),
                ),
                AUDIT => settings_versions::list(&store.db, site.id(), args),
                _ => store.invoke(&name, args, site, &initial),
            }
        })
        .await;
        match result {
            Ok(Ok(value)) => value,
            _ => settings_drafts::error("SETTINGS_STORAGE_UNAVAILABLE"),
        }
    }
}

impl ServerHandler for Settings {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_server_info(
            Implementation::new("mom-mes-settings", env!("CARGO_PKG_VERSION")),
        )
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let mut tool = Tool::new(
            GET_SETTINGS,
            "查询当前站点的设置版本、组织结构、工作中心、班次、物料、工艺及收货检验默认设置",
            json!({"type":"object","additionalProperties":false})
                .as_object()
                .unwrap()
                .clone(),
        );
        tool.annotations = Some(ToolAnnotations::new().read_only(true));
        let mut tools = vec![tool];
        for (name, description, read_only) in [
            (
                CREATE,
                "登记工作中心、班次、车间归属、物料、工艺及收货检验默认设置的草稿",
                false,
            ),
            (IMPORT, "将版本化配置模板导入为本站点设置草稿", false),
            (VALIDATE, "校验站点设置草稿及其引用", true),
            (PREVIEW, "预览候选设置及生效范围", true),
            (ACTIVATE, "启用已预览的站点设置", false),
            (RESTORE, "以历史设置创建并启用恢复版本", false),
            (AUDIT, "查询站点设置变更记录", true),
        ]
        .into_iter()
        .filter(|(name, _, _)| self.supports(name))
        {
            let schema = match name {
                CREATE | IMPORT | VALIDATE | PREVIEW => settings_drafts::schema(name),
                _ => settings_versions::schema(name),
            };
            let mut tool = Tool::new(name, description, schema.as_object().unwrap().clone());
            tool.annotations = Some(ToolAnnotations::new().read_only(read_only));
            tools.push(tool);
        }
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        Ok(CallToolResult::structured(
            self.invoke(&request.name, request.arguments.unwrap_or_default())
                .await,
        )
        .into())
    }
}
