use super::*;
use ring::signature::{UnparsedPublicKey, ECDSA_P256_SHA256_ASN1};
use std::path::PathBuf;

#[derive(Default)]
pub(super) struct TrustedTv {
    challenges: Mutex<VecDeque<(String, Instant)>>,
}

#[derive(Deserialize)]
pub struct Proof {
    key: Vec<u8>,
    challenge: String,
    signature: Vec<u8>,
}

fn key_file(key: &[u8]) -> Option<PathBuf> {
    if key.len() != 65 || key[0] != 4 {
        return None;
    }
    #[cfg(windows)]
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("WabooCast");
    #[cfg(not(windows))]
    let dir = PathBuf::from(std::env::var_os("HOME")?).join(".config/waboocast");
    let id = ring::digest::digest(&ring::digest::SHA256, key);
    let name: String = id.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    Some(dir.join("trusted-tv").join(name))
}

pub(super) async fn remember(key: &[u8]) -> std::io::Result<()> {
    let path = key_file(key).ok_or(std::io::ErrorKind::InvalidInput)?;
    tokio::fs::create_dir_all(path.parent().unwrap()).await?;
    tokio::fs::write(path, key).await
}

impl TrustedTv {
    fn issue(&self) -> Result<String, getrandom::Error> {
        let nonce = generate_token()?;
        let mut pending = self.challenges.lock().unwrap_or_else(|e| e.into_inner());
        if pending.len() >= 128 {
            pending.pop_front();
        }
        pending.push_back((nonce.clone(), Instant::now() + Duration::from_secs(30)));
        Ok(nonce)
    }

    fn verify(&self, proof: &Proof) -> bool {
        let mut pending = self.challenges.lock().unwrap_or_else(|e| e.into_inner());
        let Some(i) = pending
            .iter()
            .position(|(nonce, expiry)| nonce == &proof.challenge && *expiry > Instant::now())
        else {
            return false;
        };
        pending.remove(i);
        drop(pending);
        let message = format!("WabooCast-TV-v1:{}", proof.challenge);
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, &proof.key)
            .verify(message.as_bytes(), &proof.signature)
            .is_ok()
    }
}

pub async fn challenge(State(auth): State<AuthState>) -> Response {
    match auth.inner.tv.issue() {
        Ok(nonce) => ([(header::CACHE_CONTROL, "no-store")], nonce).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

pub async fn resume(State(auth): State<AuthState>, Json(proof): Json<Proof>) -> Response {
    let Some(path) = key_file(&proof.key) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if !auth.inner.tv.verify(&proof)
        || tokio::fs::read(path).await.ok().as_ref() != Some(&proof.key)
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match auth.issue_token() {
        Ok((token, _)) => Json(PairResponse {
            token,
            remembered: true,
        })
        .into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
    #[test]
    fn tv_signatures_require_the_right_key_and_a_fresh_challenge() {
        let tv = TrustedTv::default();
        let rng = ring::rand::SystemRandom::new();
        let alg = &ECDSA_P256_SHA256_ASN1_SIGNING;
        let doc = EcdsaKeyPair::generate_pkcs8(alg, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(alg, doc.as_ref(), &rng).unwrap();
        let challenge = tv.issue().unwrap();
        let message = format!("WabooCast-TV-v1:{challenge}");
        let mut proof = Proof {
            key: pair.public_key().as_ref().to_vec(),
            challenge,
            signature: pair
                .sign(&rng, message.as_bytes())
                .unwrap()
                .as_ref()
                .to_vec(),
        };
        assert!(tv.verify(&proof));
        assert!(!tv.verify(&proof));
        proof.challenge = tv.issue().unwrap();
        assert!(!tv.verify(&proof));
    }
}
