//! axum 路由 handler（吊销 + 签发 + 用户管理）。

use crate::state::{AppState, now_secs};
use crate::store::{
    AuditRecord, IssuerRecord, SignatureRecord, UserRecord, dim_str, normalize_hex_value,
    status_str,
};
use axum::Json;
use axum::body::Body;
use axum::extract::{Multipart, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use nemesis_verify::{
    Crl, CrlEntry, KeyStatus, RevDim, SignedResponse, TrustedKeyList, crl_match, sign_response,
};
use rand::RngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

fn internal<E: std::fmt::Display>(e: E) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

fn hex_str(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

fn extract_token(headers: &HeaderMap) -> &str {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    auth.strip_prefix("Bearer ").unwrap_or(auth)
}

// ===================== /v1/verify =====================

#[derive(Debug, Deserialize)]
pub struct VerifyReq {
    pub key_fp: Option<String>,
    pub sig_hash: Option<String>,
    pub content_hash: Option<String>,
    pub publisher: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct VerifyResp {
    pub code: String,
    pub crl_ver: u64,
    pub trusted_keys_ver: u64,
    pub revoked_at: Option<u64>,
    pub reason: Option<String>,
    pub valid_until: u64,
}

pub async fn verify(
    State(state): State<Arc<AppState>>,
    Json(req): Json<VerifyReq>,
) -> Result<Json<SignedResponse<VerifyResp>>, (StatusCode, String)> {
    let crl = state.store.list_crl().map_err(internal)?;
    let tkl = state.store.list_trusted_keys().map_err(internal)?;
    let (code, revoked_at, reason) = compute_status(&crl, &tkl, &req, now_secs());
    let resp = VerifyResp {
        code,
        crl_ver: crl.version,
        trusted_keys_ver: tkl.version,
        revoked_at,
        reason,
        valid_until: crl.valid_until,
    };
    let signed = sign_response(&resp, &state.hierarchy.root_sk).map_err(internal)?;
    Ok(Json(signed))
}

/// 请求侧 hex 指纹归一（与 store 写侧 normalize_hex_value 同源）：请求值
/// 归一小写后再比对，兼容旧数据大写行 / 混合大小写请求；publisher 自由
/// 文本原样。
fn norm_req(dim: RevDim, v: Option<&str>) -> Option<String> {
    v.map(|s| normalize_hex_value(dim, s.to_string()))
}

fn compute_status(
    crl: &Crl,
    tkl: &TrustedKeyList,
    req: &VerifyReq,
    now: u64,
) -> (String, Option<u64>, Option<String>) {
    if !tkl.keys.is_empty() {
        let kf = match norm_req(RevDim::KeyFp, req.key_fp.as_deref()) {
            Some(k) => k,
            None => return ("untrusted".into(), None, None),
        };
        let active = tkl.keys.iter().any(|k| {
            normalize_hex_value(RevDim::KeyFp, k.key_fp.clone()) == kf
                && k.status == KeyStatus::Active
                && k.not_after.map(|t| now <= t).unwrap_or(true)
        });
        if !active {
            return ("untrusted".into(), None, None);
        }
    }
    let hit = norm_req(RevDim::KeyFp, req.key_fp.as_deref())
        .and_then(|v| crl_match(crl, RevDim::KeyFp, &v))
        .or_else(|| {
            norm_req(RevDim::SigHash, req.sig_hash.as_deref())
                .and_then(|v| crl_match(crl, RevDim::SigHash, &v))
        })
        .or_else(|| {
            norm_req(RevDim::FileHash, req.content_hash.as_deref())
                .and_then(|v| crl_match(crl, RevDim::FileHash, &v))
        })
        .or_else(|| {
            norm_req(RevDim::Publisher, req.publisher.as_deref())
                .and_then(|v| crl_match(crl, RevDim::Publisher, &v))
        });
    if let Some(e) = hit {
        return ("revoked".into(), Some(e.revoked_at), Some(e.reason.clone()));
    }
    ("valid".into(), None, None)
}

// ===================== /v1/crl + /v1/trusted-keys =====================

pub async fn get_crl(
    State(state): State<Arc<AppState>>,
) -> Result<Json<SignedResponse<Crl>>, (StatusCode, String)> {
    // 调试开关：模拟 /v1/crl 故障（测 OCSP fallback 路径：CRL 挂但 /v1/crl/query 活）。默认关。
    if std::env::var("NEMESIS_DEBUG_CRL_500")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
    {
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            "debug: CRL forced 500".into(),
        ));
    }
    let crl = state.store.list_crl().map_err(internal)?;
    let signed = sign_response(&crl, &state.hierarchy.root_sk).map_err(internal)?;
    Ok(Json(signed))
}

pub async fn get_trusted_keys(
    State(state): State<Arc<AppState>>,
) -> Result<Json<SignedResponse<TrustedKeyList>>, (StatusCode, String)> {
    let tkl = state.store.list_trusted_keys().map_err(internal)?;
    let signed = sign_response(&tkl, &state.hierarchy.root_sk).map_err(internal)?;
    Ok(Json(signed))
}

// ===================== /v1/crl/query（OCSP-like 单条查询）=====================

/// OCSP-like 单条查询：纯查 CRL（不查 trusted_keys），返被根签的 OcspResp。
/// 与 `/v1/verify` 区别：verify 含 trusted_keys 准入检查；本端点纯吊销查询（DLL 用）。
pub async fn crl_query(
    State(state): State<Arc<AppState>>,
    Json(req): Json<nemesis_verify::revocation::OcspReq>,
) -> Result<Json<SignedResponse<nemesis_verify::revocation::OcspResp>>, (StatusCode, String)> {
    let crl = state.store.list_crl().map_err(internal)?;
    let hit = norm_req(RevDim::KeyFp, req.key_fp.as_deref())
        .and_then(|v| crl_match(&crl, RevDim::KeyFp, &v))
        .or_else(|| {
            norm_req(RevDim::SigHash, req.sig_hash.as_deref())
                .and_then(|v| crl_match(&crl, RevDim::SigHash, &v))
        })
        .or_else(|| {
            norm_req(RevDim::FileHash, req.content_hash.as_deref())
                .and_then(|v| crl_match(&crl, RevDim::FileHash, &v))
        })
        .or_else(|| {
            norm_req(RevDim::Publisher, req.publisher.as_deref())
                .and_then(|v| crl_match(&crl, RevDim::Publisher, &v))
        });
    let resp = match hit {
        Some(e) => nemesis_verify::revocation::OcspResp {
            code: "revoked".into(),
            dim: Some(e.dim),
            value: Some(e.value.clone()),
            revoked_at: Some(e.revoked_at),
            reason: Some(e.reason.clone()),
            crl_ver: crl.version,
        },
        None => nemesis_verify::revocation::OcspResp {
            code: "valid".into(),
            dim: None,
            value: None,
            revoked_at: None,
            reason: None,
            crl_ver: crl.version,
        },
    };
    let signed = sign_response(&resp, &state.hierarchy.root_sk).map_err(internal)?;
    Ok(Json(signed))
}

// ===================== /v1/admin/revoke + trusted-key =====================

#[derive(Debug, Deserialize)]
pub struct RevokeReq {
    pub dim: RevDim,
    pub value: String,
    pub reason: String,
}

pub async fn admin_revoke(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<RevokeReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    check_admin(&state, &headers)?;
    let entry = CrlEntry {
        dim: req.dim,
        value: req.value.clone(),
        reason: req.reason.clone(),
        revoked_at: now_secs(),
    };
    let ver = state.store.add_revoke(entry).map_err(internal)?;
    state
        .store
        .add_audit(AuditRecord {
            id: 0,
            timestamp: now_secs(),
            action: "revoke".into(),
            operator: "admin".into(),
            dim: Some(dim_str(req.dim).to_string()),
            value: Some(req.value),
            reason: Some(req.reason),
            detail: None,
        })
        .map_err(internal)?;
    Ok(Json(serde_json::json!({ "crl_version": ver })))
}

pub async fn admin_trusted_key(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<nemesis_verify::TrustedKey>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    check_admin(&state, &headers)?;
    let ver = state
        .store
        .upsert_trusted_key(req.clone())
        .map_err(internal)?;
    state
        .store
        .add_audit(AuditRecord {
            id: 0,
            timestamp: now_secs(),
            action: "trust_upsert".into(),
            operator: "admin".into(),
            dim: None,
            value: Some(req.key_fp),
            reason: Some(status_str(req.status).to_string()),
            detail: None,
        })
        .map_err(internal)?;
    Ok(Json(serde_json::json!({ "trusted_keys_version": ver })))
}

// ===================== /v1/audit + /v1/signatures + /v1/admin/users =====================

pub async fn get_audit(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Vec<AuditRecord>>, (StatusCode, String)> {
    check_admin(&state, &headers)?;
    Ok(Json(state.store.list_audit(200).map_err(internal)?))
}

pub async fn list_signatures(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Vec<SignatureRecord>>, (StatusCode, String)> {
    check_admin(&state, &headers)?;
    Ok(Json(state.store.list_signatures(200).map_err(internal)?))
}

pub async fn list_users(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Vec<UserRecord>>, (StatusCode, String)> {
    check_admin(&state, &headers)?;
    Ok(Json(state.store.list_users().map_err(internal)?))
}

// ===================== /v1/sign（云端签发 — 文件上传）=====================

pub async fn sign_upload(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Response, (StatusCode, String)> {
    // 验 user token（签发鉴权，不同用户不同 token）
    let user_token = extract_token(&headers);
    let user = state
        .store
        .get_user_by_token(user_token)
        .map_err(internal)?
        .ok_or((StatusCode::UNAUTHORIZED, "invalid user token".into()))?;

    // multipart 解析：file（二进制）+ publisher（可选文本）
    let mut file_bytes: Option<Vec<u8>> = None;
    let mut publisher_override: Option<String> = None;
    while let Some(field) = multipart.next_field().await.map_err(internal)? {
        match field.name() {
            Some("file") => {
                file_bytes = Some(field.bytes().await.map_err(internal)?.to_vec());
            }
            Some("publisher") => {
                publisher_override = Some(field.text().await.map_err(internal)?);
            }
            _ => {}
        }
    }
    let file_bytes = file_bytes.ok_or((StatusCode::BAD_REQUEST, "missing 'file' field".into()))?;
    let publisher = publisher_override.or(user.publisher);

    let signed_at = now_secs();

    // 按用户关联发行方选签名私钥 + 证书集（default=keygen leaf；其他=动态发行方）
    let (issuer_sk, issuer_certs, issuer_pub): (
        p256::ecdsa::SigningKey,
        Vec<nemesis_verify::cert::Certificate>,
        p256::ecdsa::VerifyingKey,
    ) = if user.issuer_name == "default" {
        (
            state.hierarchy.leaf_sk.clone(),
            state.hierarchy.chain(),
            state.hierarchy.leaf_vk(),
        )
    } else {
        let issuer = state
            .store
            .get_issuer_by_name(&user.issuer_name)
            .map_err(internal)?
            .ok_or((
                StatusCode::BAD_REQUEST,
                format!("issuer '{}' not found", user.issuer_name),
            ))?;
        let sk =
            nemesis_verify::crypto::signing_key_from_hex(&issuer.issuer_sk).map_err(internal)?;
        // chain blob（serialize_chain 形态）→ 证书集 [leaf, issuing, root]
        let certs = nemesis_verify::cert::parse_chain_blob(
            &nemesis_verify::hex_util::hex_decode_vec(&issuer.chain).map_err(internal)?,
        )
        .map_err(internal)?;
        let vk =
            nemesis_verify::crypto::verifying_key_from_hex(&issuer.issuer_pub).map_err(internal)?;
        (sk, certs, vk)
    };

    // v4 Authenticode 签发：PE → CMS + Certificate Table，ELF/raw → CMS +
    // v4 footer 载体（分派在 sign_content_v4 内，与 verify 同源）；证书集随签名走。
    let signed_file = nemesis_verify::verify::sign_content_v4(
        &file_bytes,
        &issuer_sk,
        signed_at,
        &issuer_certs,
        publisher.as_deref(),
    )
    .map_err(internal)?;

    // registry 元数据：content_hash 与 CMS messageDigest 同源（v4_content_digest
    // 单一权威定义——verify_bytes 吊销 FileHash 维传的是 CMS 内嵌 digest，记账侧
    // 存别的口径会让该维度永远查不中）+ key_fp（发行方公钥指纹）
    let content_hash: [u8; 32] =
        nemesis_verify::verify::v4_content_digest(&file_bytes).map_err(internal)?;
    let key_fp: [u8; 32] =
        nemesis_verify::crypto::key_fp(&nemesis_verify::crypto::public_key_bytes(&issuer_pub));
    // sig_hash = SHA-256(SignerInfo.signature DER)，从签名文件解析（CRL 单签名吊销维度）。
    // v4 CMS 签发后 latest_sig_hash 必然可解析——解析不出 = 结构性故障，诚实失败不记账。
    let sig_hash: [u8; 32] = nemesis_verify::view::latest_sig_hash(&signed_file)
        .ok_or_else(|| internal("signed file has no parseable v4 signature (sig_hash)"))?;

    state
        .store
        .add_signature(&SignatureRecord {
            sig_hash: hex_str(&sig_hash),
            key_fp: hex_str(&key_fp),
            publisher: publisher.clone(),
            signed_at,
            content_hash: hex_str(&content_hash),
            user_name: Some(user.name.clone()),
            issuer_name: Some(user.issuer_name.clone()),
            registered_at: now_secs(),
        })
        .map_err(internal)?;

    // 返签名文件 binary（浏览器下载）
    Response::builder()
        .header("content-type", "application/octet-stream")
        .header(
            "content-disposition",
            "attachment; filename=\"signed-file\"",
        )
        .body(Body::from(signed_file))
        .map_err(internal)
}

// ===================== /v1/admin/user（创建用户/发 token）=====================

#[derive(Debug, Deserialize)]
pub struct CreateUserReq {
    pub name: String,
    pub publisher: Option<String>,
    /// 关联发行方（缺省 default = keygen 默认 issuer）
    pub issuer_name: Option<String>,
}

pub async fn admin_create_user(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CreateUserReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    check_admin(&state, &headers)?;
    let issuer_name = req
        .issuer_name
        .clone()
        .unwrap_or_else(|| "default".to_string());
    // 校验发行方存在（default 跳过；动态发行方要在 issuers 表）
    if issuer_name != "default" {
        let exists = state
            .store
            .get_issuer_by_name(&issuer_name)
            .map_err(internal)?;
        if exists.is_none() {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("issuer '{}' not found", issuer_name),
            ));
        }
    }
    let mut token_bytes = [0u8; 32];
    OsRng.fill_bytes(&mut token_bytes);
    let token = hex_str(&token_bytes);
    state
        .store
        .add_user(
            &token,
            &req.name,
            req.publisher.as_deref(),
            &issuer_name,
            now_secs(),
        )
        .map_err(internal)?;
    // 审计留痕（BUG-20261217-025：「admin 操作全留痕」契约下四个变更端点唯一漏网；
    // token 不入审计——凭据不复制进第二张表，detail 记 issuer/publisher 归属）。
    let detail = match req.publisher.as_deref() {
        Some(p) => format!("issuer={issuer_name}, publisher={p}"),
        None => format!("issuer={issuer_name}"),
    };
    state
        .store
        .add_audit(AuditRecord {
            id: 0,
            timestamp: now_secs(),
            action: "user_create".into(),
            operator: "admin".into(),
            dim: None,
            value: Some(req.name.clone()),
            reason: None,
            detail: Some(detail),
        })
        .map_err(internal)?;
    Ok(Json(
        serde_json::json!({ "token": token, "name": req.name, "issuer_name": issuer_name }),
    ))
}

// ===================== /v1/admin/issuer（创建动态发行方证书）=====================

#[derive(Debug, Deserialize)]
pub struct CreateIssuerReq {
    pub name: String,
}

/// 创建发行方：生成 P-256 keypair → 发行锚 CA 签 leaf 代码签名证书（v4 X.509）→ 存 issuers 表。
/// 私钥 server 持有（开发者拿 token，签发时 server 用对应发行方私钥签）。
pub async fn admin_create_issuer(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CreateIssuerReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    check_admin(&state, &headers)?;
    let name = req.name.trim();
    if name.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "issuer name cannot be empty".into(),
        ));
    }
    if name == "default" {
        return Err((StatusCode::BAD_REQUEST, "name 'default' is reserved".into()));
    }
    // BUG-20261213-032：拒绝同名发行方重复创建，防静默覆写既有签名私钥与证书。
    if state
        .store
        .get_issuer_by_name(name)
        .map_err(internal)?
        .is_some()
    {
        return Err((
            StatusCode::CONFLICT,
            format!("issuer '{}' already exists", name),
        ));
    }
    let kp = nemesis_verify::crypto::generate_key_pair();
    let issuer_vk =
        nemesis_verify::crypto::verifying_key_from_hex(&kp.public_key).map_err(internal)?;
    // 发行锚（issuing CA）签 leaf 代码签名证书（5y，EKU codeSigning）
    let leaf_cert = nemesis_verify::keygen::issue_x509(
        &issuer_vk,
        &state.hierarchy.issuing_sk,
        &nemesis_verify::cert::ski_value(&state.hierarchy.issuing_vk()).map_err(internal)?,
        nemesis_verify::cert::TbsInput {
            subject_cn: name,
            subject_org: Some(nemesis_verify::keygen::ORG),
            issuer_cn: nemesis_verify::keygen::CN_ISSUING,
            issuer_org: Some(nemesis_verify::keygen::ORG),
            is_ca: false,
            path_len: None,
            ku_digital_signature: true,
            ku_key_cert_sign: false,
            ku_crl_sign: false,
            eku_code_signing: true,
            not_before_unix: now_secs().saturating_sub(3600),
            not_after_unix: now_secs() + 5 * 365 * 86400,
        },
    )
    .map_err(internal)?;
    // chain = [leaf, issuing, root]（v4 含根——嵌入 ≠ 信任）
    let chain = nemesis_verify::cert::serialize_chain(&[
        leaf_cert.clone(),
        state.hierarchy.issuing_cert.clone(),
        state.hierarchy.root_cert.clone(),
    ]);
    let rec = IssuerRecord {
        name: name.to_string(),
        issuer_sk: kp.private_key,
        issuer_pub: kp.public_key,
        issuer_cert: hex_str(leaf_cert.to_der()),
        chain: hex_str(&chain),
        created_at: now_secs(),
    };
    state.store.add_issuer(&rec).map_err(internal)?;
    state
        .store
        .add_audit(AuditRecord {
            id: 0,
            timestamp: now_secs(),
            action: "issuer_create".into(),
            operator: "admin".into(),
            dim: None,
            value: Some(name.to_string()),
            reason: None,
            detail: Some(rec.issuer_pub.clone()),
        })
        .map_err(internal)?;
    Ok(Json(
        serde_json::json!({ "name": name, "issuer_pub": rec.issuer_pub }),
    ))
}

/// 列发行方（不返私钥）。
pub async fn list_issuers(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    check_admin(&state, &headers)?;
    let issuers = state.store.list_issuers().map_err(internal)?;
    let out: Vec<serde_json::Value> = issuers
        .iter()
        .map(|i| {
            serde_json::json!({ "name": i.name, "issuer_pub": i.issuer_pub, "created_at": i.created_at })
        })
        .collect();
    Ok(Json(serde_json::Value::Array(out)))
}

// ===================== health + 鉴权 =====================

pub async fn health() -> &'static str {
    "ok"
}

fn check_admin(state: &AppState, headers: &HeaderMap) -> Result<(), (StatusCode, String)> {
    if state.admin_token.is_empty() {
        return Err((
            StatusCode::UNAUTHORIZED,
            "admin token not configured (refuse all admin ops)".into(),
        ));
    }
    let token = extract_token(headers);
    if token.is_empty() || token != state.admin_token {
        return Err((StatusCode::UNAUTHORIZED, "invalid admin token".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
