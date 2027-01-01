//! Checking an OpenID Connect ID token: who signed in, as the provider signed it.

use aws_lc_rs::signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::Value;

/// How far this machine's clock may be behind the provider's.
const CLOCK_SKEW_SECS: u64 = 60;

/// What the token has to say to be for this sign-in.
pub(crate) struct Expected<'a> {
    pub issuer: &'a str,
    pub audience: &'a str,
    pub nonce: &'a str,
    /// Unix seconds.
    pub now: u64,
}

/// The claims of `token`, if one of `jwks`'s keys signed it (RS256) and it is for this sign-in.
pub(crate) fn verify(token: &str, jwks: &Value, want: &Expected<'_>) -> Result<Value, String> {
    let mut parts = token.split('.');
    let (Some(header), Some(claims), Some(signature), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err("it isn't a signed token".into());
    };
    let decode = |part: &str| URL_SAFE_NO_PAD.decode(part).map_err(|e| e.to_string());
    let json = |part: &str| -> Result<Value, String> {
        serde_json::from_slice(&decode(part)?).map_err(|e| e.to_string())
    };
    let head = json(header)?;
    // Only this one: taking the token's word for it would let it ask for `none`.
    if head["alg"] != "RS256" {
        return Err(format!("it is signed with {}, not RS256", head["alg"]));
    }
    let kid = head["kid"].as_str().ok_or("it doesn't name its key")?;
    let key = jwks["keys"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|k| k["kid"] == kid && k["kty"] == "RSA")
        .ok_or("it is signed with a key OpenAI doesn't list")?;
    let part = |name: &str| decode(key[name].as_str().unwrap_or_default());
    let signed = &token[..header.len() + 1 + claims.len()];
    RsaPublicKeyComponents {
        n: part("n")?,
        e: part("e")?,
    }
    .verify(
        &RSA_PKCS1_2048_8192_SHA256,
        signed.as_bytes(),
        &decode(signature)?,
    )
    .map_err(|_| "its signature is wrong")?;

    let claims = json(claims)?;
    if claims["iss"] != want.issuer {
        return Err("another server issued it".into());
    }
    let for_us = match &claims["aud"] {
        Value::String(aud) => aud == want.audience,
        // More than one audience: others could have asked for it too.
        Value::Array(all) => all.len() == 1 && all[0] == want.audience,
        _ => false,
    };
    if !for_us {
        return Err("it is for another app".into());
    }
    if claims["nonce"] != want.nonce {
        return Err("it is from another sign-in".into());
    }
    if claims["exp"]
        .as_u64()
        .is_none_or(|exp| exp.saturating_add(CLOCK_SKEW_SECS) <= want.now)
    {
        return Err("it has expired (is this machine's clock right?)".into());
    }
    if claims["sub"].as_str().is_none_or(str::is_empty) {
        return Err("it doesn't say who signed in".into());
    }
    Ok(claims)
}
