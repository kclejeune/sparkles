//! `rmcp::ServerHandler` implementation for [`Adapter`].

use super::{
    Adapter, LIST_TTL_MS, RESOURCE_TTL_MS, SUPPORTED, StopOnDrop, TOOL_SET, TOOLS_TTL_MS,
    Transport, context_error, fallback_result, implementation, modern, object, request_id,
    response_slot, set_server_info,
};
use crate::auth::Principal;
use crate::mcp::complete::{Request as CompleteRequest, Target};
use crate::mcp::context::{ContextError, PROMPTS, templates};
use crate::mcp::errors::{ErrorContext, ToolError};
use crate::mcp::notify::{Change, Watch};
use crate::mcp::retained::{
    COMPACT_CLASSIFY_RECEIPT_RESERVE, CommittedFallback, RetainedCallResult,
    RetainedResourceParams, RetainedResourceResult, StagedResponse,
    bounded_committed_classify_receipt, bounded_why_empty_summary, encoded_json_len,
    placeholder_task_result,
};
use crate::mcp::tasks::{TaskOutcome, TaskSnapshot};
use crate::mcp::{Outcome, UnknownTool};
use rmcp::model::{
    CacheScope, CallToolRequestParams, CallToolResponse, CallToolResult, CancelTaskParams,
    CompleteRequestParams, CompleteResult, CompletionInfo, CreateTaskResult, CustomRequest,
    CustomResult, DetailedTask, DiscoverResult, GetPromptRequestParams, GetPromptResponse,
    GetPromptResult, GetTaskParams, GetTaskResult, InitializeRequestParams, InitializeResult,
    ListPromptsResult, ListResourceTemplatesResult, ListResourcesResult, ListToolsResult,
    MetaObject, PaginatedRequestParams, Prompt, PromptArgument, PromptMessage, ProtocolVersion,
    ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, Reference, Resource,
    ResourceContents, ResourceTemplate, Role, ServerCapabilities, ServerConfig, SubscriptionFilter,
    TaskPayload, Tool, ToolAnnotations, UpdateTaskParams,
};
use rmcp::service::{NotificationContext, RequestContext, RoleServer, SubscriptionContext};
use rmcp::{ErrorData as McpError, ServerHandler};
use serde_json::Value;
use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

impl ServerHandler for Adapter {
    fn get_info(&self) -> ServerConfig {
        let mut capabilities = ServerCapabilities::builder()
            .enable_completions()
            .enable_prompts()
            .enable_resources()
            .enable_resources_list_changed()
            .enable_resources_subscribe()
            .enable_tools()
            .enable_tool_list_changed()
            .enable_tasks()
            .build();
        capabilities.experimental = Some(
            [(TOOL_SET.to_string(), self.tool_set())]
                .into_iter()
                .collect(),
        );
        ServerConfig::new(capabilities)
            .with_server_info(implementation())
            .with_instructions(self.instructions())
            // the newest version with an `initialize` handshake
            .with_protocol_version(ProtocolVersion::V_2025_11_25)
    }

    /// The legacy handshake: as rmcp's, without `resources.subscribe`, which only
    /// `subscriptions/listen` of revision `2026-07-28` serves.
    async fn initialize(
        &self,
        request: InitializeRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, McpError> {
        ctx.peer.set_peer_info(request.clone());
        let mut r = self.negotiate_initialize(&request)?;
        if let Some(res) = r.capabilities.resources.as_mut() {
            res.subscribe = None;
        }
        Ok(r)
    }

    /// A session of the `initialize` era gets `notifications/tools/list_changed` and
    /// `notifications/resources/list_changed` on its stream from now on.
    async fn on_initialized(&self, ctx: NotificationContext<RoleServer>) {
        let principal = match self.transport {
            Transport::Stdio => Some(Principal::local()),
            Transport::Http => ctx
                .extensions
                .get::<axum::http::request::Parts>()
                .and_then(|parts| parts.extensions.get::<Principal>().cloned()),
        };
        let Some(p) = principal else { return };
        let Ok(permit) = self.server.shared.subscriptions.clone().try_acquire_owned() else {
            tracing::warn!(target: "sparkles::mcp::adapter", "MCP: too many subscriptions; a session gets no change notifications");
            return;
        };
        let watch = Watch {
            tools: true,
            resources: true,
            uris: Vec::new(),
        };
        let Some(mut watcher) = self.server.watcher_async(p, watch).await else {
            return;
        };
        let interval = self.server.cfg().watch_interval;
        let peer = ctx.peer;
        tokio::spawn(async move {
            let _permit = permit;
            let closed = async {
                while !peer.is_transport_closed() {
                    tokio::time::sleep(interval).await;
                }
            };
            tokio::pin!(closed);
            loop {
                let change = tokio::select! {
                    c = watcher.next() => c,
                    () = &mut closed => return,
                };
                let sent = match change {
                    Change::Tools => peer.notify_tool_list_changed().await,
                    Change::Resources => peer.notify_resource_list_changed().await,
                    Change::Updated(_) => Ok(()),
                };
                if sent.is_err() {
                    return;
                }
            }
        });
    }

    fn accepted_subscription_filter(
        &self,
        requested: &SubscriptionFilter,
    ) -> Option<SubscriptionFilter> {
        Some(requested.supported_by(&self.get_info().capabilities))
    }

    /// `subscriptions/listen`: the changes the client asked for, as its caller sees them,
    /// until it cancels the request or the server shuts down.
    async fn listen(&self, sub: SubscriptionContext) -> Result<(), McpError> {
        let p = self.principal(sub.request_context())?;
        let Ok(_permit) = self.server.shared.subscriptions.clone().try_acquire_owned() else {
            return Err(McpError::internal_error(
                "too many subscriptions; retry later",
                None,
            ));
        };
        let accepted = sub.accepted().clone();
        let raw_uris = accepted.resource_subscriptions.unwrap_or_default();
        let uris = crate::mcp::notify::validate_watch_uris(&raw_uris)
            .map_err(|msg| McpError::invalid_params(msg, None))?;
        let watch = Watch {
            tools: accepted.tools_list_changed == Some(true),
            resources: accepted.resources_list_changed == Some(true),
            uris,
        };
        let sink = sub.sink();
        let mut watcher = tokio::select! {
            w = self.server.watcher_async(p, watch) => match w {
                Some(w) => w,
                None => return Ok(()),
            },
            () = sub.cancelled() => return Ok(()),
        };
        loop {
            let change = tokio::select! {
                c = watcher.next() => c,
                () = sub.cancelled() => return Ok(()),
            };
            let sent = match change {
                Change::Tools => sink.notify_tool_list_changed().await,
                Change::Resources => sink.notify_resource_list_changed().await,
                Change::Updated(uri) => sink.notify_resource_updated(uri).await,
            };
            if sent.is_err() {
                return Ok(());
            }
        }
    }

    async fn complete(
        &self,
        request: CompleteRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CompleteResult, McpError> {
        let call = self.call(&ctx, Arc::default()).await?;
        let target = match request.r#ref {
            Reference::Prompt(p) => Target::Prompt(p.name),
            Reference::Resource(r) => Target::Template(r.uri),
            _ => return Err(McpError::invalid_params("unknown reference", None)),
        };
        let req = CompleteRequest {
            target,
            argument: request.argument.name,
            value: request.argument.value,
            context: request
                .context
                .and_then(|c| c.arguments)
                .unwrap_or_default(),
        };
        let c = self
            .server
            .complete(req, call)
            .await
            .map_err(context_error)?;
        let more = c.total > c.values.len();
        let info = CompletionInfo::with_pagination(c.values, Some(c.total as u32), more)
            .map_err(|e| McpError::internal_error(e, None))?;
        Ok(CompleteResult::new(info))
    }

    async fn get_task(
        &self,
        request: GetTaskParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, McpError> {
        let p = self.principal(&ctx)?;
        match self
            .server
            .shared
            .tasks
            .get_retained(&p.access_id(), &request.task_id)?
        {
            TaskSnapshot::Detailed(task) => Ok(GetTaskResult::new(task)),
            TaskSnapshot::CompletedRetained { task, result } => {
                if ctx.ct.is_cancelled() {
                    return Err(McpError::internal_error("request cancelled", None));
                }
                if let Some(slot) = response_slot(&ctx) {
                    let cancel = Arc::new(AtomicBool::new(ctx.ct.is_cancelled()));
                    let mut control = sparkles::task::Control::with_cancel(cancel.clone());
                    control.deadline = Instant::now().checked_add(self.server.cfg().max_timeout);
                    let frame_budget = match result.fresh_frame_budget(control.clone()) {
                        Ok(fb) => fb,
                        Err(error) => {
                            if let Some(fb) = result.committed_fallback() {
                                slot.park(StagedResponse::TaskFallback {
                                    id: ctx.id.clone(),
                                    task: Box::new(task.clone()),
                                    receipt: fb.receipt.clone(),
                                    modern: result.modern(),
                                    control,
                                    reserve: fb.reserve.clone(),
                                    trim_on_drop: result.preparation().clone(),
                                });
                                return Ok(placeholder_task_result(task));
                            }
                            return Err(context_error(ContextError::Tool(
                                self.server.call_error_with_id(&request_id(&ctx), error),
                            )));
                        }
                    };
                    if ctx.ct.is_cancelled() {
                        cancel.store(true, Ordering::Relaxed);
                        return Err(McpError::internal_error("request cancelled", None));
                    }
                    slot.park(StagedResponse::TaskCompleted {
                        id: ctx.id.clone(),
                        task: Box::new(task.clone()),
                        result,
                        frame_budget,
                        cancel,
                    });
                    Ok(placeholder_task_result(task))
                } else {
                    Ok(GetTaskResult::new(DetailedTask::new(
                        task,
                        TaskPayload::Completed {
                            result: result.to_json_object(),
                        },
                    )))
                }
            }
        }
    }

    async fn cancel_task(
        &self,
        request: CancelTaskParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<(), McpError> {
        let p = self.principal(&ctx)?;
        self.server
            .shared
            .tasks
            .cancel(&p.access_id(), &request.task_id)
    }

    async fn update_task(
        &self,
        request: UpdateTaskParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<(), McpError> {
        let p = self.principal(&ctx)?;
        self.server
            .shared
            .tasks
            .update(&p.access_id(), &request.task_id)
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(&SUPPORTED)
    }

    async fn discover(&self, _ctx: RequestContext<RoleServer>) -> Result<DiscoverResult, McpError> {
        Ok(
            DiscoverResult::from_server_info(SUPPORTED.to_vec(), self.get_info())
                .with_ttl_ms(LIST_TTL_MS)
                .with_cache_scope(self.scope()),
        )
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let p = self.principal(&ctx)?;
        let names: Vec<&str> = self.server.tools_for(&p).iter().map(|t| t.name).collect();
        let mut tools: Vec<Tool> = self
            .tools
            .iter()
            .filter(|t| names.contains(&t.name.as_ref()))
            .cloned()
            .collect();
        let cfg = self.server.cfg();
        let timeout = (cfg.max_timeout_secs(), cfg.default_timeout_secs());
        for st in self.server.stored_tools(&p) {
            let mut tool = Tool::default();
            tool.title = Some(format!("{} ({})", st.query, st.dataset.name));
            tool.description = Some(Cow::Owned(st.description()));
            tool.input_schema =
                object(&st.input_schema(cfg.max_rows, cfg.max_bytes, timeout.clone()));
            // a stored update writes, as sparql_update does
            let writes = st.kind == sparkles::stored::Kind::Update;
            let mut a = ToolAnnotations::new().read_only(!writes).open_world(false);
            if writes {
                a = a.destructive(true).idempotent(false);
            }
            tool.annotations = Some(a);
            tool.name = Cow::Owned(st.name);
            tools.push(tool);
        }
        let mut r = ListToolsResult::with_all_items(tools);
        // Unlike the static handshake, this listing runs as the actual caller.
        // Keep discovery available even when the profile omits list_datasets.
        let visible = self.server.visible(&p);
        let datasets: Vec<_> = visible.iter().map(|d| d.name.as_str()).collect();
        r.meta.get_or_insert_with(MetaObject::default).insert(
            "io.sparkles/target".into(),
            serde_json::json!({
                "transport": match self.transport { Transport::Stdio => "stdio", Transport::Http => "http" },
                "datasets": datasets,
                "defaultDataset": match datasets.as_slice() { [name] => Some(name), _ => None },
                "limits": self.server.caller_limits(&p),
            }),
        );
        if modern(&ctx) {
            // stored queries make the listing differ by caller and over time
            r = r.with_ttl_ms(TOOLS_TTL_MS).with_cache_scope(self.scope());
            set_server_info(r.meta.get_or_insert_with(MetaObject::default));
        }
        Ok(r)
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        let call = self.call(&ctx, Arc::default()).await?;
        let resources = self
            .server
            .resources(&call)
            .into_iter()
            .map(|r| {
                Resource::new(r.uri, r.name)
                    .with_title(r.kind.title())
                    .with_description(r.kind.description())
                    .with_mime_type(r.kind.mime_type())
            })
            .collect();
        let mut r = ListResourcesResult::with_all_items(resources);
        if modern(&ctx) {
            r = r
                .with_ttl_ms(RESOURCE_TTL_MS)
                .with_cache_scope(CacheScope::Private);
        }
        Ok(r)
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, McpError> {
        let list = templates()
            .into_iter()
            .map(|(uri, name, kind)| {
                ResourceTemplate::new(uri, name)
                    .with_title(kind.title())
                    .with_description(kind.description())
                    .with_mime_type(kind.mime_type())
            })
            .collect();
        let mut r = ListResourceTemplatesResult::with_all_items(list);
        if modern(&ctx) {
            r = r
                .with_ttl_ms(LIST_TTL_MS)
                .with_cache_scope(CacheScope::Public);
        }
        Ok(r)
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        let cancel = Arc::new(AtomicBool::new(false));
        let call = self.call(&ctx, cancel.clone()).await?;
        let prep = call.preparation.clone();
        let mut server = self.server.clone();
        let delivery = matches!(
            crate::mcp::context::parse_uri(&request.uri),
            Some((_, crate::mcp::context::Kind::Live, _))
        )
        .then(|| server.track_delivery(cancel.clone()));
        // A stdio client can read the newline and ask for the next page before
        // the writer drops the previous delivery hook. Wait without holding a
        // watch lock, then resolve the URI and check access again as usual.
        if delivery.is_some()
            && self.transport == Transport::Stdio
            && let Some(deadline) = prep.as_ref().and_then(|p| p.control().deadline)
        {
            tokio::select! {
                biased;
                () = ctx.ct.cancelled() => {
                    return Err(McpError::internal_error("live read cancelled", None));
                }
                () = tokio::time::sleep_until(deadline.into()) => {
                    let error = server.call_error(&call, sparkles::Error::Timeout);
                    return Err(context_error(ContextError::Tool(error)));
                }
                result = self.server.wait_for_live_read(&request.uri) => {
                    result.map_err(|_| McpError::internal_error("live watch lookup failed", None))?;
                }
            }
        }
        let work = server.read_resource(&request.uri, call);
        tokio::pin!(work);
        let read = tokio::select! {
            biased;
            () = ctx.ct.cancelled() => {
                cancel.store(true, Ordering::Relaxed);
                work.await
            }
            r = &mut work => r,
        };
        if delivery.is_some() && ctx.ct.is_cancelled() {
            cancel.store(true, Ordering::Release);
            return Err(McpError::internal_error("live read cancelled", None));
        }
        let (kind, text) = read.map_err(context_error)?;
        // Live events are consumed by each read and must never be replayed from cache.
        let ttl_ms = if kind == crate::mcp::context::Kind::Live {
            0
        } else {
            RESOURCE_TTL_MS
        };
        let modern = modern(&ctx);
        if let Some(slot) = response_slot(&ctx)
            && let Some(prep) = prep.as_ref()
        {
            let map_err = |error: sparkles::Error| {
                context_error(ContextError::Tool(
                    self.server.call_error_with_id(&request_id(&ctx), error),
                ))
            };
            let budget =
                sparkles::sparql::output::NativeBudget::from_preparation(prep).map_err(map_err)?;
            let owned = budget.text(&text).map_err(map_err)?;
            drop(text);
            let mut retained = RetainedResourceResult::new(RetainedResourceParams {
                uri: request.uri.clone(),
                mime_type: kind.mime_type(),
                text: owned,
                modern,
                ttl_ms,
                cache_scope: CacheScope::Private,
                budget,
                preparation: prep.clone(),
            })
            .map_err(map_err)?;
            if let Some(delivery) = delivery {
                delivery.arm(&slot);
                retained.delivery = Some(delivery);
            }
            slot.park(StagedResponse::Resource {
                id: ctx.id.clone(),
                result: retained,
            });
            return Ok(ReadResourceResult::new(Vec::new())
                .with_ttl_ms(ttl_ms)
                .with_cache_scope(CacheScope::Private)
                .into());
        }
        let contents = vec![
            ResourceContents::text(text, request.uri.clone()).with_mime_type(kind.mime_type()),
        ];
        if let Some(delivery) = delivery {
            delivery.encoded();
        }
        // resources hold data: fresh for 30 s, and only for this caller
        Ok(ReadResourceResult::new(contents)
            .with_ttl_ms(ttl_ms)
            .with_cache_scope(CacheScope::Private)
            .into())
    }

    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, McpError> {
        let prompts = PROMPTS
            .iter()
            .map(|p| {
                let args = p
                    .arguments
                    .iter()
                    .map(|a| {
                        PromptArgument::new(a.name)
                            .with_description(a.description)
                            .with_required(a.required)
                    })
                    .collect();
                Prompt::new(p.name, Some(p.description), Some(args)).with_title(p.title)
            })
            .collect();
        let mut r = ListPromptsResult::with_all_items(prompts);
        if modern(&ctx) {
            r = r
                .with_ttl_ms(LIST_TTL_MS)
                .with_cache_scope(CacheScope::Public);
        }
        Ok(r)
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, McpError> {
        let call = self.call(&ctx, Arc::default()).await?;
        let args = request.arguments.unwrap_or_default();
        let (description, text) = self
            .server
            .prompt(&request.name, &args, &call)
            .map_err(context_error)?;
        Ok(
            GetPromptResult::new(vec![PromptMessage::new_text(Role::User, text)])
                .with_description(description)
                .into(),
        )
    }

    /// rmcp hands over a request whose parameters do not parse as a custom request:
    /// for a method this server implements that is invalid params, not an unknown method.
    async fn on_custom_request(
        &self,
        request: CustomRequest,
        _ctx: RequestContext<RoleServer>,
    ) -> Result<CustomResult, McpError> {
        const KNOWN: [&str; 14] = [
            "initialize",
            "server/discover",
            "tools/list",
            "tools/call",
            "resources/list",
            "resources/templates/list",
            "resources/read",
            "prompts/list",
            "prompts/get",
            "completion/complete",
            "subscriptions/listen",
            "tasks/get",
            "tasks/cancel",
            "tasks/update",
        ];
        if KNOWN.contains(&request.method.as_str()) {
            let hint = if request.method == "tools/call" {
                ": `name` must be a string and `arguments` an object"
            } else {
                ""
            };
            Err(McpError::invalid_params(
                format!("invalid parameters for {}{hint}", request.method),
                None,
            ))
        } else {
            Err(McpError::new(
                rmcp::model::ErrorCode::METHOD_NOT_FOUND,
                request.method,
                None,
            ))
        }
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let cancel = Arc::new(AtomicBool::new(false));
        let call = self.call(&ctx, cancel.clone()).await?;
        let name = request.name.to_string();
        if !self.server.known(&call.principal, &name) {
            return Err(McpError::invalid_params(
                format!("Unknown tool: {name}"),
                None,
            ));
        }
        // a task belongs to its caller's identity and scope bound together, so a token
        // with narrower scopes cannot read the result of a broader one
        let owner = call.principal.access_id();
        let args = request.arguments.unwrap_or_default();
        let modern = modern(&ctx);
        let mut server = self.server.clone();
        let delivery = (name == "watch_query").then(|| server.track_delivery(cancel.clone()));
        let prep = call.preparation.clone();
        let req_id_str = request_id(&ctx);
        // C18 §9.5: `assert_facts` asks a client that declared elicitation to choose
        // between possible duplicates (an `input_required` result, which only a modern
        // client may receive), and applies the answers of its retry
        let responses = request.input_responses;
        let can_elicit = modern
            && ctx
                .client_capabilities()
                .is_some_and(|c| c.elicitation.is_some());
        let asked: Arc<std::sync::Mutex<Option<rmcp::model::InputRequiredResult>>> = Arc::default();
        let ask_slot = asked.clone();
        // Pre-reserve compact write-receipt credit BEFORE `ontology_classify` can
        // commit a taxonomy write so the reservation stays alive from pre-commit
        // through retention and wire delivery without allocating outside the ledger.
        // Only such a write sizes its echoed request ID, by counting its encoding
        // without allocating a copy. A count that cannot be made refuses the write.
        let classify_write = name == "ontology_classify"
            && args
                .get("target")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
            && args.get("dryRun") != Some(&Value::Bool(true));
        let compact_reserve_bytes = (classify_write && prep.is_some()).then(|| {
            encoded_json_len(&ctx.id)
                .and_then(|len| u64::try_from(len).ok())
                .and_then(|len| COMPACT_CLASSIFY_RECEIPT_RESERVE.checked_add(len))
        });
        // The call runs on its own task, so that it can outlive this request as a task
        // of the tasks extension. Until then, dropping this future stops it.
        let mut stop = StopOnDrop(Some(cancel.clone()));
        let mut work: tokio::task::JoinHandle<TaskOutcome> = tokio::spawn(async move {
            let max_secs = server.cfg().max_timeout.as_secs_f64();
            let err_ctx = ErrorContext {
                timeout_secs: max_secs,
                max_timeout_secs: max_secs,
                prefix_names: &[],
                request_id: &req_id_str,
            };
            let mut compact_pre = None;
            if let Some(reserve_bytes) = compact_reserve_bytes
                && let Some(prep) = prep.as_ref()
            {
                let pre =
                    sparkles::sparql::output::NativeBudget::from_preparation(prep).and_then(|b| {
                        let reserve_bytes = reserve_bytes.ok_or_else(|| prep.exhausted())?;
                        let r = b.reserve(reserve_bytes)?;
                        b.check()?;
                        Ok((b, Arc::new(parking_lot::Mutex::new(Some(r)))))
                    });
                match pre {
                    Ok(pair) => compact_pre = Some(pair),
                    Err(err) => {
                        return TaskOutcome::Fallback(fallback_result(
                            Err(err_ctx.engine(err)),
                            modern,
                        ));
                    }
                }
            }
            let outcome = if name == "assert_facts" {
                let (o, ask) =
                    crate::mcp::elicit::assert_facts(&server, args, call, responses, can_elicit)
                        .await;
                if let Some(a) = ask
                    && let Ok(mut s) = ask_slot.lock()
                {
                    *s = Some(a);
                }
                o
            } else {
                match server.call(&name, args, call).await {
                    Ok(o) => o,
                    Err(UnknownTool(name)) => Err(ToolError::new(
                        "unknown-tool",
                        404,
                        format!("Unknown tool: {name}"),
                    )),
                }
            };
            match prep.as_ref() {
                Some(prep) => {
                    if name == "why_empty"
                        && let Ok(Outcome::Structured(v)) = outcome
                    {
                        match RetainedCallResult::from_structured_ref(&v, prep, modern) {
                            Ok(retained) => TaskOutcome::Retained(retained),
                            Err(err) => {
                                let is_mem = matches!(
                                    err,
                                    sparkles::Error::BudgetExceeded(b)
                                        if matches!(
                                            b.kind,
                                            sparkles::BudgetKind::Memory
                                                | sparkles::BudgetKind::ServerMemory
                                        )
                                );
                                if is_mem && let Some(summary) = bounded_why_empty_summary(&v) {
                                    drop(v);
                                    TaskOutcome::Fallback(fallback_result(
                                        Ok(Outcome::Structured(summary)),
                                        modern,
                                    ))
                                } else {
                                    drop(v);
                                    TaskOutcome::Fallback(fallback_result(
                                        Err(err_ctx.engine(err)),
                                        modern,
                                    ))
                                }
                            }
                        }
                    } else if name == "ontology_classify"
                        && let Ok(Outcome::Structured(v)) = outcome
                    {
                        let fallback = bounded_committed_classify_receipt(&v).map(|receipt| {
                            CommittedFallback {
                                receipt,
                                reserve: compact_pre.as_ref().map(|(_, r)| r.clone()),
                            }
                        });
                        match RetainedCallResult::from_structured_ref_with_fallback(
                            &v,
                            prep,
                            modern,
                            fallback.clone(),
                        ) {
                            Ok(retained) => {
                                drop(compact_pre);
                                TaskOutcome::Retained(retained)
                            }
                            Err(err) => {
                                drop(v);
                                if let Some(fb) = fallback {
                                    if let Some((budget, _)) = compact_pre.take() {
                                        TaskOutcome::Retained(
                                            RetainedCallResult::from_committed_fallback(
                                                fb, budget, prep, modern,
                                            ),
                                        )
                                    } else {
                                        TaskOutcome::Fallback(fallback_result(
                                            Ok(Outcome::Structured(fb.receipt)),
                                            modern,
                                        ))
                                    }
                                } else {
                                    drop(compact_pre);
                                    TaskOutcome::Fallback(fallback_result(
                                        Err(err_ctx.engine(err)),
                                        modern,
                                    ))
                                }
                            }
                        }
                    } else {
                        drop(compact_pre);
                        match RetainedCallResult::from_outcome(outcome, prep, modern, &err_ctx) {
                            Ok(retained) => TaskOutcome::Retained(retained),
                            Err(err) => TaskOutcome::Fallback(fallback_result(Err(err), modern)),
                        }
                    }
                }
                None => TaskOutcome::Fallback(fallback_result(outcome, modern)),
            }
        });
        let transport_slot = response_slot(&ctx);
        let finish_sync = |r: Result<TaskOutcome, tokio::task::JoinError>| -> CallToolResponse {
            if let Some(a) = asked.lock().ok().and_then(|mut s| s.take()) {
                return CallToolResponse::InputRequired(a);
            }
            match r {
                Ok(TaskOutcome::Retained(mut retained)) => {
                    if let Some(slot) = &transport_slot {
                        if let Some(delivery) = &delivery {
                            delivery.arm(slot);
                            retained.delivery = Some(delivery.clone());
                        }
                        slot.park(StagedResponse::Tool {
                            id: ctx.id.clone(),
                            result: retained,
                        });
                        CallToolResult::default().into()
                    } else {
                        let result = retained.to_call_tool_result();
                        if let Some(delivery) = &delivery
                            && result.is_error != Some(true)
                        {
                            delivery.encoded();
                        }
                        result.into()
                    }
                }
                Ok(TaskOutcome::Fallback(r)) => {
                    if let Some(delivery) = &delivery
                        && r.is_error != Some(true)
                    {
                        if let Some(slot) = &transport_slot {
                            delivery.arm(slot);
                        }
                        delivery.encoded();
                    }
                    r.into()
                }
                Err(e) => {
                    tracing::error!(target: "sparkles::mcp::adapter", "MCP tool call failed: {e}");
                    fallback_result(Err(ToolError::internal(&request_id(&ctx))), modern).into()
                }
            }
        };
        // a client that declared the tasks extension gets a task for a call that runs
        // longer than `task_after`
        let tasks = &self.server.shared.tasks;
        // A session watch must be delivered with this response. A detached
        // task could outlive its session or never have its URI collected.
        let as_task = delivery.is_none()
            && ctx
                .client_capabilities()
                .is_some_and(|c| c.supports_tasks())
            && tasks.can_start();
        let after = tokio::time::sleep(self.server.cfg().task_after);
        // `notifications/cancelled` (stdio, legacy sessions) and a closed connection
        // (stateless HTTP) cancel the request's token: stop the engine at its next
        // check. rmcp sends no response for a cancelled request, so drop `work`'s output
        // without parking into `transport_slot`.
        tokio::select! {
            biased;
            () = ctx.ct.cancelled() => {
                cancel.store(true, Ordering::Relaxed);
                let _ = work.await;
                stop.0 = None;
                if let Some(slot) = &transport_slot {
                    slot.close();
                }
                return Ok(CallToolResult::default().into());
            }
            r = &mut work => {
                stop.0 = None;
                return Ok(finish_sync(r));
            }
            () = after, if as_task => {}
        }
        if ctx.ct.is_cancelled() {
            cancel.store(true, Ordering::Relaxed);
            let _ = work.await;
            stop.0 = None;
            if let Some(slot) = &transport_slot {
                slot.close();
            }
            return Ok(CallToolResult::default().into());
        }
        // Recheck `MAX_RUNNING` and request cancellation atomically at detachment; if
        // capacity filled while waiting for `task_after`, keep running this call
        // synchronously without cancelling `work`. If cancellation races detachment
        // before the caller can receive the task ID, retire the task immediately so no
        // unreachable task or retained credit lingers.
        let mut work = match tasks.try_start_retained(owner, work, cancel.clone(), Some(&ctx.ct)) {
            Ok(task) => {
                stop.0 = None;
                let server_for_retire = self.server.clone();
                let task_id = task.task_id.clone();
                let slot_open = transport_slot.as_ref().is_none_or(|slot| {
                    let server_hook = server_for_retire.clone();
                    let id_hook = task_id.clone();
                    slot.arm_cancel_hook(move || server_hook.shared.tasks.retire(&id_hook))
                });
                if !slot_open || ctx.ct.is_cancelled() {
                    server_for_retire.shared.tasks.retire(&task_id);
                    if let Some(slot) = &transport_slot {
                        slot.close();
                    }
                    return Ok(CallToolResult::default().into());
                }
                return Ok(CallToolResponse::Task(CreateTaskResult::new(task)));
            }
            Err(work) => work,
        };
        tokio::select! {
            biased;
            () = ctx.ct.cancelled() => {
                cancel.store(true, Ordering::Relaxed);
                let _ = work.await;
                stop.0 = None;
                if let Some(slot) = &transport_slot {
                    slot.close();
                }
                Ok(CallToolResult::default().into())
            }
            r = &mut work => {
                stop.0 = None;
                Ok(finish_sync(r))
            }
        }
    }
}
