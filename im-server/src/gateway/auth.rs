//! JWT 本地验签(协议文档第 1 节)。IM 层只持公钥,不回源。
//!
//! 校验项:签名(RS256/ES256,按 `kid` 选钥)、`exp`、`aud=payim-im`、`sub` 为 u64 uid、
//! `did` 必须等于 `AuthReq.device_id`。吊销(`jti`/uid)通过 [`RevocationChecker`] 注入,
//! 生产实现读 Redis 吊销集合(不在本任务范围),默认不吊销。
//!
//! JWKS 拉取/轮换未实现:当前从 PEM 文件加载静态公钥集合,见 [`JwtVerifier::add_pem`]。

use async_trait::async_trait;
use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
use serde::Deserialize;

pub const AUDIENCE: &str = "payim-im";

#[derive(Debug, Deserialize)]
struct Claims {
    sub: String,
    exp: i64,
    #[serde(default)]
    jti: Option<String>,
    #[serde(default)]
    did: Option<String>,
}

/// 验签通过后的身份。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub uid: u64,
    pub jti: Option<String>,
    /// token 到期时间(unix 毫秒)。
    pub expire_at_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthError {
    /// 签名/格式/aud 等不合法。
    Invalid,
    Expired,
    /// `did` 与 `device_id` 不一致或缺失。
    DeviceMismatch,
    Revoked,
}

impl AuthError {
    pub fn label(self) -> &'static str {
        match self {
            AuthError::Invalid => "invalid",
            AuthError::Expired => "expired",
            AuthError::DeviceMismatch => "device_mismatch",
            AuthError::Revoked => "revoked",
        }
    }
}

#[async_trait]
pub trait RevocationChecker: Send + Sync + 'static {
    async fn is_revoked(&self, uid: u64, jti: Option<&str>) -> bool;
}

pub struct NoRevocation;

#[async_trait]
impl RevocationChecker for NoRevocation {
    async fn is_revoked(&self, _uid: u64, _jti: Option<&str>) -> bool {
        false
    }
}

#[derive(Clone)]
struct KeyEntry {
    kid: Option<String>,
    alg: Algorithm,
    key: DecodingKey,
}

/// access token 最长有效期(秒)。协议建议 ≤ 2h,这里给 24h 上限:签发方配置错误或密钥泄露时,
/// 不会出现"永不过期"的令牌被长期接受。
pub const DEFAULT_MAX_TOKEN_TTL_S: i64 = 24 * 3600;

#[derive(Clone)]
pub struct JwtVerifier {
    keys: Vec<KeyEntry>,
    max_ttl_s: i64,
}

impl Default for JwtVerifier {
    fn default() -> Self {
        Self {
            keys: Vec::new(),
            max_ttl_s: DEFAULT_MAX_TOKEN_TTL_S,
        }
    }
}

impl JwtVerifier {
    pub fn new() -> Self {
        Self::default()
    }

    /// 调整令牌最长有效期(`exp - now` 超过则拒绝)。
    pub fn with_max_ttl_s(mut self, secs: i64) -> Self {
        self.max_ttl_s = secs;
        self
    }

    /// 加载 PEM 公钥。仅允许 RS256 / ES256。
    pub fn add_pem(
        &mut self,
        kid: Option<&str>,
        alg: Algorithm,
        pem: &[u8],
    ) -> Result<(), jsonwebtoken::errors::Error> {
        assert!(
            matches!(alg, Algorithm::RS256 | Algorithm::ES256),
            "production keys must be RS256/ES256"
        );
        let key = match alg {
            Algorithm::RS256 => DecodingKey::from_rsa_pem(pem)?,
            _ => DecodingKey::from_ec_pem(pem)?,
        };
        self.keys.push(KeyEntry {
            kid: kid.map(str::to_owned),
            alg,
            key,
        });
        Ok(())
    }

    /// 仅供本地开发/压测:HS256 共享密钥。生产环境不得启用(main 里有显式开关与告警)。
    pub fn add_dev_hs256(&mut self, secret: &[u8]) {
        // 空密钥等于任何人都能签发令牌(例如 compose 里写成 `IM_JWT_DEV_HS256_SECRET: ""`),直接忽略。
        if secret.is_empty() {
            return;
        }
        self.keys.push(KeyEntry {
            kid: None,
            alg: Algorithm::HS256,
            key: DecodingKey::from_secret(secret),
        });
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// 验签并检查 `did`。吊销检查由调用方在此之后做(需要 await)。
    pub fn verify(&self, token: &str, device_id: &str, now_ms: i64) -> Result<Identity, AuthError> {
        self.verify_inner(token, Some(device_id), now_ms)
    }

    /// HTTP 接口鉴权:同样的验签/有效期规则,但不要求绑定设备(`did`)。
    pub fn verify_http(&self, token: &str, now_ms: i64) -> Result<Identity, AuthError> {
        self.verify_inner(token, None, now_ms)
    }

    fn verify_inner(
        &self,
        token: &str,
        device_id: Option<&str>,
        now_ms: i64,
    ) -> Result<Identity, AuthError> {
        let header = decode_header(token).map_err(|_| AuthError::Invalid)?;
        let entry = self
            .keys
            .iter()
            .find(|k| k.alg == header.alg && (header.kid.is_none() || k.kid == header.kid))
            .ok_or(AuthError::Invalid)?;

        let mut v = Validation::new(entry.alg);
        v.set_audience(&[AUDIENCE]);
        v.set_required_spec_claims(&["exp", "aud", "sub"]);
        v.leeway = 5;
        v.validate_nbf = true;
        let data = decode::<Claims>(token, &entry.key, &v).map_err(|e| match e.kind() {
            jsonwebtoken::errors::ErrorKind::ExpiredSignature => AuthError::Expired,
            _ => AuthError::Invalid,
        })?;
        let c = data.claims;
        let uid: u64 = c.sub.parse().map_err(|_| AuthError::Invalid)?;
        if uid == 0 {
            // uid 0 是系统身份,不允许作为连接用户。
            return Err(AuthError::Invalid);
        }
        if let Some(device_id) = device_id {
            match c.did.as_deref() {
                Some(d) if !device_id.is_empty() && d == device_id => {}
                _ => return Err(AuthError::DeviceMismatch),
            }
        }
        let expire_at_ms = c.exp.saturating_mul(1000);
        if expire_at_ms <= now_ms {
            return Err(AuthError::Expired);
        }
        // 拒绝有效期异常长的令牌(防永不过期令牌)。
        if expire_at_ms - now_ms > self.max_ttl_s.saturating_mul(1000) + 5_000 {
            return Err(AuthError::Invalid);
        }
        Ok(Identity {
            uid,
            jti: c.jti,
            expire_at_ms,
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use jsonwebtoken::{encode, EncodingKey, Header};
    use serde_json::json;

    pub const EC_PRIV: &str = "-----BEGIN PRIVATE KEY-----\nMIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgdZFGgsS43DjBwL9s\nTjNR96JkzY+wYLfbjp0Nk7ildb+hRANCAAR5231Sb7H+cIO7jWGMDReXcUULwhm5\nANxYmbWmhR1D9yGhE3jKxPlw8UuXqYI4WpS3lDZkL2v/i2fDBTcEVrhZ\n-----END PRIVATE KEY-----\n";
    pub const EC_PUB: &str = "-----BEGIN PUBLIC KEY-----\nMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEedt9Um+x/nCDu41hjA0Xl3FFC8IZ\nuQDcWJm1poUdQ/choRN4ysT5cPFLl6mCOFqUt5Q2ZC9r/4tnwwU3BFa4WQ==\n-----END PUBLIC KEY-----\n";

    pub fn now_s() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
    }

    pub fn es256_token(sub: &str, did: &str, exp: i64, aud: &str) -> String {
        let mut h = Header::new(Algorithm::ES256);
        h.kid = Some("k1".into());
        encode(
            &h,
            &json!({"sub": sub, "did": did, "exp": exp, "aud": aud, "jti": "j1"}),
            &EncodingKey::from_ec_pem(EC_PRIV.as_bytes()).unwrap(),
        )
        .unwrap()
    }

    fn verifier() -> JwtVerifier {
        let mut v = JwtVerifier::new();
        v.add_pem(Some("k1"), Algorithm::ES256, EC_PUB.as_bytes())
            .unwrap();
        v
    }

    #[test]
    fn es256_ok() {
        let t = es256_token("42", "dev1", now_s() + 600, AUDIENCE);
        let id = verifier().verify(&t, "dev1", now_s() * 1000).unwrap();
        assert_eq!(id.uid, 42);
        assert_eq!(id.jti.as_deref(), Some("j1"));
    }

    #[test]
    fn rejects_bad_cases() {
        let v = verifier();
        let now = now_s();
        let ok = es256_token("42", "dev1", now + 600, AUDIENCE);
        assert_eq!(
            v.verify(&ok, "other", now * 1000),
            Err(AuthError::DeviceMismatch)
        );
        let expired = es256_token("42", "dev1", now - 600, AUDIENCE);
        assert_eq!(
            v.verify(&expired, "dev1", now * 1000),
            Err(AuthError::Expired)
        );
        let bad_aud = es256_token("42", "dev1", now + 600, "someone-else");
        assert_eq!(
            v.verify(&bad_aud, "dev1", now * 1000),
            Err(AuthError::Invalid)
        );
        let bad_sub = es256_token("abc", "dev1", now + 600, AUDIENCE);
        assert_eq!(
            v.verify(&bad_sub, "dev1", now * 1000),
            Err(AuthError::Invalid)
        );
        let zero = es256_token("0", "dev1", now + 600, AUDIENCE);
        assert_eq!(v.verify(&zero, "dev1", now * 1000), Err(AuthError::Invalid));
        assert_eq!(
            v.verify("garbage", "dev1", now * 1000),
            Err(AuthError::Invalid)
        );
        // 篡改签名
        let mut tampered = ok.clone();
        tampered.pop();
        tampered.push(if ok.ends_with('A') { 'B' } else { 'A' });
        assert_eq!(
            v.verify(&tampered, "dev1", now * 1000),
            Err(AuthError::Invalid)
        );
    }

    #[test]
    fn rejects_overlong_ttl_and_future_nbf() {
        let v = verifier();
        let now = now_s();
        // 有效期 10 年的令牌:签名合法也不接受。
        let forever = es256_token("42", "dev1", now + 10 * 365 * 86_400, AUDIENCE);
        assert_eq!(
            v.verify(&forever, "dev1", now * 1000),
            Err(AuthError::Invalid)
        );
        // 刚好在上限内可以通过。
        let ok = es256_token("42", "dev1", now + DEFAULT_MAX_TOKEN_TTL_S, AUDIENCE);
        assert!(v.verify(&ok, "dev1", now * 1000).is_ok());
        // nbf 在未来:拒绝。
        let mut h = Header::new(Algorithm::ES256);
        h.kid = Some("k1".into());
        let nbf = encode(
            &h,
            &json!({"sub":"42","did":"dev1","exp": now+600,"nbf": now+300,"aud":AUDIENCE}),
            &EncodingKey::from_ec_pem(EC_PRIV.as_bytes()).unwrap(),
        )
        .unwrap();
        assert_eq!(v.verify(&nbf, "dev1", now * 1000), Err(AuthError::Invalid));
    }

    #[test]
    fn alg_none_and_missing_exp_rejected() {
        let v = verifier();
        let now = now_s();
        // alg=none 的无签名令牌。
        let b64 = |s: &str| {
            use std::fmt::Write as _;
            // 手写 base64url(无填充),避免引入依赖。
            const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
            let b = s.as_bytes();
            let mut out = String::new();
            for c in b.chunks(3) {
                let n = (u32::from(c[0]) << 16)
                    | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
                    | u32::from(*c.get(2).unwrap_or(&0));
                for i in 0..=c.len() {
                    let _ = out.write_char(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
                }
            }
            out
        };
        let none = format!(
            "{}.{}.",
            b64(r#"{"alg":"none","typ":"JWT"}"#),
            b64(&format!(
                r#"{{"sub":"42","did":"dev1","exp":{},"aud":"{}"}}"#,
                now + 600,
                AUDIENCE
            ))
        );
        assert_eq!(v.verify(&none, "dev1", now * 1000), Err(AuthError::Invalid));
        // 缺 exp。
        let mut h = Header::new(Algorithm::ES256);
        h.kid = Some("k1".into());
        let no_exp = encode(
            &h,
            &json!({"sub":"42","did":"dev1","aud":AUDIENCE}),
            &EncodingKey::from_ec_pem(EC_PRIV.as_bytes()).unwrap(),
        )
        .unwrap();
        assert_eq!(
            v.verify(&no_exp, "dev1", now * 1000),
            Err(AuthError::Invalid)
        );
    }

    #[test]
    fn empty_hs256_secret_is_ignored() {
        // 回归(混沌场景 6):空的开发密钥曾被当作有效 HS256 密钥,任何人可用空密钥签发令牌。
        let mut v = JwtVerifier::new();
        v.add_dev_hs256(b"");
        assert!(v.is_empty());
        let t = encode(
            &Header::new(Algorithm::HS256),
            &json!({"sub":"42","did":"dev1","exp": now_s()+600,"aud":AUDIENCE}),
            &EncodingKey::from_secret(b""),
        )
        .unwrap();
        assert!(v.verify(&t, "dev1", now_s() * 1000).is_err());
    }

    #[test]
    fn hs256_token_rejected_by_production_verifier() {
        // 防止算法混淆:只配置了 ES256 公钥时,HS256 令牌不得通过。
        let t = encode(
            &Header::new(Algorithm::HS256),
            &json!({"sub":"42","did":"d","exp": now_s()+600,"aud":AUDIENCE}),
            &EncodingKey::from_secret(EC_PUB.as_bytes()),
        )
        .unwrap();
        assert_eq!(
            verifier().verify(&t, "d", now_s() * 1000),
            Err(AuthError::Invalid)
        );
    }
}
