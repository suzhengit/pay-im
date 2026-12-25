//! HTTP 接口。
//!
//! - 用户接口 `/v1/*`:`Authorization: Bearer <JWT>`(与 WS 同一验签配置,但不要求绑定设备),
//!   提供好友、群、会话列表的最小管理能力,供 web-demo 与联调使用。
//! - 内部接口 `/internal/v1/*`:`X-Internal-Key`,常量时间比较,未配置(或短于 16 字节)一律 403。
//!   契约见 docs/internal-api.md。

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use crate::core::types::{group_conv_id, parse_conv_id, ConvKind, Uid};
use crate::core::{Clock, CoreError, GroupInfo, MessageStore, SocialStore};
use crate::gateway::server::ct_eq;
use crate::gateway::JwtVerifier;

/// 单群成员上限。
pub const MAX_GROUP_MEMBERS: usize = 500;
/// 单次邀请/建群最多带的 uid 数。
pub const MAX_UIDS_PER_REQUEST: usize = 200;
const MAX_GROUP_NAME_CHARS: usize = 64;
/// 内部密钥最短长度,过短视为未配置。
pub const MIN_INTERNAL_KEY_LEN: usize = 16;

#[derive(Clone)]
pub struct ApiState {
    pub store: Arc<dyn MessageStore>,
    pub social: Arc<dyn SocialStore>,
    pub jwt: Arc<JwtVerifier>,
    pub clock: Arc<dyn Clock>,
    internal_key: Option<Arc<String>>,
}

impl ApiState {
    pub fn new(
        store: Arc<dyn MessageStore>,
        social: Arc<dyn SocialStore>,
        jwt: JwtVerifier,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            store,
            social,
            jwt: Arc::new(jwt),
            clock,
            internal_key: None,
        }
    }

    /// 配置内部接口密钥。为空或短于 [`MIN_INTERNAL_KEY_LEN`] 时视为未配置(内部接口全部 403)。
    pub fn with_internal_key(mut self, key: Option<String>) -> Self {
        self.internal_key = key
            .filter(|k| k.len() >= MIN_INTERNAL_KEY_LEN)
            .map(Arc::new);
        self
    }
}

pub fn router(state: ApiState) -> Router {
    Router::new()
        .route("/v1/friends", post(add_friend).get(list_friends))
        .route("/v1/groups", post(create_group))
        .route("/v1/groups/:id", get(get_group))
        .route("/v1/groups/:id/members", post(invite_members))
        .route("/v1/groups/:id/members/:uid", delete(remove_member))
        .route("/v1/groups/:id/join", post(join_group))
        .route("/v1/groups/:id/leave", post(leave_group))
        .route("/v1/conversations", get(list_conversations))
        .route(
            "/internal/v1/conversations/:id/members",
            get(internal_members),
        )
        .with_state(state)
}

// ---------------------------------------------------------------- 错误

pub struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }
    fn bad(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "INVALID_ARGUMENT", message)
    }
    fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "NOT_FOUND", "not found")
    }
    fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, "FORBIDDEN", message)
    }
}

impl From<CoreError> for ApiError {
    fn from(e: CoreError) -> Self {
        tracing::error!(error = %e, "http api storage error");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "INTERNAL",
            "internal error",
        )
    }
}

#[derive(Serialize)]
struct ErrBody<'a> {
    code: &'a str,
    message: &'a str,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(ErrBody {
                code: self.code,
                message: &self.message,
            }),
        )
            .into_response()
    }
}

type ApiResult<T> = Result<Json<T>, ApiError>;

fn authenticate(st: &ApiState, headers: &HeaderMap) -> Result<Uid, ApiError> {
    let unauth = || ApiError::new(StatusCode::UNAUTHORIZED, "AUTH_FAILED", "unauthorized");
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or_else(unauth)?;
    st.jwt
        .verify_http(token, st.clock.now_ms())
        .map(|id| id.uid)
        .map_err(|_| unauth())
}

fn check_internal(st: &ApiState, headers: &HeaderMap) -> Result<(), ApiError> {
    // 未配置即 403(而不是 401/放行):默认拒绝。
    let Some(expect) = st.internal_key.as_ref() else {
        return Err(ApiError::forbidden("internal api disabled"));
    };
    let ok = headers
        .get("x-internal-key")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|k| ct_eq(k.as_bytes(), expect.as_bytes()));
    if ok {
        Ok(())
    } else {
        Err(ApiError::forbidden("invalid internal key"))
    }
}

// ---------------------------------------------------------------- 好友

#[derive(Deserialize)]
struct AddFriendReq {
    uid: Uid,
}

#[derive(Serialize)]
struct AddFriendResp {
    friend_uid: Uid,
    /// `true`:本次新建立;`false`:早已是好友(幂等)。
    created: bool,
}

/// 直接建立双向好友(最小实现,无申请/同意流程)。
async fn add_friend(
    State(st): State<ApiState>,
    headers: HeaderMap,
    Json(req): Json<AddFriendReq>,
) -> ApiResult<AddFriendResp> {
    let me = authenticate(&st, &headers)?;
    if req.uid == 0 || req.uid == me {
        return Err(ApiError::bad("invalid uid"));
    }
    let created = st.social.add_friend(me, req.uid, st.clock.now_ms()).await?;
    Ok(Json(AddFriendResp {
        friend_uid: req.uid,
        created,
    }))
}

#[derive(Serialize)]
struct FriendsResp {
    friends: Vec<Uid>,
}

async fn list_friends(State(st): State<ApiState>, headers: HeaderMap) -> ApiResult<FriendsResp> {
    let me = authenticate(&st, &headers)?;
    Ok(Json(FriendsResp {
        friends: st.social.friends(me).await?,
    }))
}

// ---------------------------------------------------------------- 群

#[derive(Serialize)]
struct GroupResp {
    group_id: u64,
    conv_id: String,
    name: String,
    owner_uid: Uid,
    open_join: bool,
    created_at_ms: i64,
    members: Vec<Uid>,
}

fn group_resp(g: GroupInfo, members: Vec<Uid>) -> GroupResp {
    GroupResp {
        conv_id: group_conv_id(g.group_id),
        group_id: g.group_id,
        name: g.name,
        owner_uid: g.owner_uid,
        open_join: g.open_join,
        created_at_ms: g.created_at_ms,
        members,
    }
}

fn clean_uids(uids: &[Uid]) -> Result<Vec<Uid>, ApiError> {
    if uids.len() > MAX_UIDS_PER_REQUEST {
        return Err(ApiError::bad("too many uids"));
    }
    if uids.contains(&0) {
        return Err(ApiError::bad("invalid uid"));
    }
    let mut v = uids.to_vec();
    v.sort_unstable();
    v.dedup();
    Ok(v)
}

#[derive(Deserialize)]
struct CreateGroupReq {
    name: String,
    #[serde(default)]
    member_uids: Vec<Uid>,
    #[serde(default)]
    open_join: bool,
}

fn valid_name(name: &str) -> Option<String> {
    let n = name.trim();
    (!n.is_empty() && n.chars().count() <= MAX_GROUP_NAME_CHARS && !n.chars().any(char::is_control))
        .then(|| n.to_string())
}

async fn create_group(
    State(st): State<ApiState>,
    headers: HeaderMap,
    Json(req): Json<CreateGroupReq>,
) -> ApiResult<GroupResp> {
    let me = authenticate(&st, &headers)?;
    let name = valid_name(&req.name).ok_or_else(|| ApiError::bad("invalid group name"))?;
    let mut members = clean_uids(&req.member_uids)?;
    members.push(me);
    members.sort_unstable();
    members.dedup();
    if members.len() > MAX_GROUP_MEMBERS {
        return Err(ApiError::bad("too many members"));
    }
    let info = st
        .social
        .create_group(me, &name, req.open_join, st.clock.now_ms())
        .await?;
    for uid in &members {
        st.store.add_group_member(info.group_id, *uid).await?;
    }
    Ok(Json(group_resp(info, members)))
}

async fn load_group(st: &ApiState, id: u64) -> Result<GroupInfo, ApiError> {
    st.social
        .group_info(id)
        .await?
        .ok_or_else(ApiError::not_found)
}

/// 非成员看群一律 404,不泄露群是否存在。
async fn get_group(
    State(st): State<ApiState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> ApiResult<GroupResp> {
    let me = authenticate(&st, &headers)?;
    if !st.store.is_group_member(id, me).await? {
        return Err(ApiError::not_found());
    }
    let info = load_group(&st, id).await?;
    let members = st.store.group_members(id).await?;
    Ok(Json(group_resp(info, members)))
}

#[derive(Deserialize)]
struct InviteReq {
    uids: Vec<Uid>,
}

#[derive(Serialize)]
struct MembersResp {
    group_id: u64,
    members: Vec<Uid>,
}

async fn add_members(st: &ApiState, group_id: u64, uids: &[Uid]) -> Result<Vec<Uid>, ApiError> {
    let mut members = st.store.group_members(group_id).await?;
    let new: Vec<Uid> = uids
        .iter()
        .copied()
        .filter(|u| !members.contains(u))
        .collect();
    if members.len() + new.len() > MAX_GROUP_MEMBERS {
        return Err(ApiError::bad("too many members"));
    }
    for u in &new {
        st.store.add_group_member(group_id, *u).await?;
    }
    members.extend(new);
    members.sort_unstable();
    Ok(members)
}

/// 群成员邀请他人入群。
async fn invite_members(
    State(st): State<ApiState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Json(req): Json<InviteReq>,
) -> ApiResult<MembersResp> {
    let me = authenticate(&st, &headers)?;
    if !st.store.is_group_member(id, me).await? {
        return Err(ApiError::not_found());
    }
    load_group(&st, id).await?;
    let uids = clean_uids(&req.uids)?;
    if uids.is_empty() {
        return Err(ApiError::bad("uids is empty"));
    }
    let members = add_members(&st, id, &uids).await?;
    Ok(Json(MembersResp {
        group_id: id,
        members,
    }))
}

/// 自行加入,仅限 `open_join` 的群。
async fn join_group(
    State(st): State<ApiState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> ApiResult<MembersResp> {
    let me = authenticate(&st, &headers)?;
    let info = load_group(&st, id).await?;
    if !info.open_join && !st.store.is_group_member(id, me).await? {
        return Err(ApiError::forbidden("group is invite-only"));
    }
    let members = add_members(&st, id, &[me]).await?;
    Ok(Json(MembersResp {
        group_id: id,
        members,
    }))
}

/// 群主移除成员。群主自己不能被移除(解散未实现)。
async fn remove_member(
    State(st): State<ApiState>,
    headers: HeaderMap,
    Path((id, uid)): Path<(u64, Uid)>,
) -> ApiResult<MembersResp> {
    let me = authenticate(&st, &headers)?;
    let info = load_group(&st, id).await?;
    if !st.store.is_group_member(id, me).await? {
        return Err(ApiError::not_found());
    }
    if info.owner_uid != me {
        return Err(ApiError::forbidden("only the owner can remove members"));
    }
    if uid == info.owner_uid {
        return Err(ApiError::bad("owner cannot be removed"));
    }
    st.store.remove_group_member(id, uid).await?;
    Ok(Json(MembersResp {
        group_id: id,
        members: st.store.group_members(id).await?,
    }))
}

async fn leave_group(
    State(st): State<ApiState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> ApiResult<MembersResp> {
    let me = authenticate(&st, &headers)?;
    let info = load_group(&st, id).await?;
    if info.owner_uid == me {
        return Err(ApiError::bad("owner cannot leave"));
    }
    st.store.remove_group_member(id, me).await?;
    Ok(Json(MembersResp {
        group_id: id,
        members: st.store.group_members(id).await?,
    }))
}

// ---------------------------------------------------------------- 会话列表

#[derive(Serialize)]
struct ConvItem {
    conv_id: String,
    /// `single` / `group`
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    peer_uid: Option<Uid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    group_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    max_seq: u64,
    read_seq: u64,
    unread: u64,
    last_msg_time_ms: i64,
}

#[derive(Serialize)]
struct ConvsResp {
    conversations: Vec<ConvItem>,
}

async fn list_conversations(
    State(st): State<ApiState>,
    headers: HeaderMap,
) -> ApiResult<ConvsResp> {
    let me = authenticate(&st, &headers)?;
    let mut convs = st.store.user_convs(me).await?;
    // 最近有消息的在前;同一毫秒按 conv_id 排,保证输出确定。
    convs.sort_by(|a, b| {
        b.last_msg_time_ms
            .cmp(&a.last_msg_time_ms)
            .then_with(|| a.conv_id.cmp(&b.conv_id))
    });
    let gids: Vec<u64> = convs
        .iter()
        .filter_map(|c| match parse_conv_id(&c.conv_id) {
            Some(ConvKind::Group(g)) => Some(g),
            _ => None,
        })
        .collect();
    let names: HashMap<u64, String> = st
        .social
        .group_infos(&gids)
        .await?
        .into_iter()
        .map(|g| (g.group_id, g.name))
        .collect();
    let conversations = convs
        .into_iter()
        .filter_map(|c| {
            let (kind, peer_uid, group_id, name) = match parse_conv_id(&c.conv_id)? {
                ConvKind::Single(a, b) => ("single", Some(if a == me { b } else { a }), None, None),
                ConvKind::Group(g) => ("group", None, Some(g), names.get(&g).cloned()),
            };
            Some(ConvItem {
                unread: c.max_seq.saturating_sub(c.read_seq),
                conv_id: c.conv_id,
                kind,
                peer_uid,
                group_id,
                name,
                max_seq: c.max_seq,
                read_seq: c.read_seq,
                last_msg_time_ms: c.last_msg_time_ms,
            })
        })
        .collect();
    Ok(Json(ConvsResp { conversations }))
}

// ---------------------------------------------------------------- 内部接口

#[derive(Serialize)]
struct InternalMembers {
    conv_id: String,
    #[serde(rename = "type")]
    kind: &'static str,
    members: Vec<Uid>,
}

/// pay-service 校验群成员(群红包领取资格等)。会话 id 取 `g:{id}` 或 `s:{a}:{b}`。
async fn internal_members(
    State(st): State<ApiState>,
    headers: HeaderMap,
    Path(conv_id): Path<String>,
) -> ApiResult<InternalMembers> {
    check_internal(&st, &headers)?;
    let parsed = parse_conv_id(&conv_id).ok_or_else(|| ApiError::bad("invalid conv_id"))?;
    let (kind, members) = match parsed {
        ConvKind::Single(a, b) => ("single", vec![a, b]),
        ConvKind::Group(g) => {
            let m = st.store.group_members(g).await?;
            if m.is_empty() {
                return Err(ApiError::not_found());
            }
            ("group", m)
        }
    };
    Ok(Json(InternalMembers {
        conv_id,
        kind,
        members,
    }))
}
