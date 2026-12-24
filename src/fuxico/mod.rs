use reqwest::Client;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize)]
pub struct FuxicoShareRequest {
    pub file_name: String,
    pub file_size: i64,
    pub mime_type: String,
    pub cafofo_token: String,
    pub cafofo_stream_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FuxicoShareResponse {
    pub slug: String,
    pub url: String,
    pub x_token: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FuxicoDeleteResponse {
    pub success: bool,
    pub slug: Option<String>,
}

pub struct FuxicoClient {
    client: Client,
    base_url: String,
    token: String,
    validation_token: String,
}

impl FuxicoClient {
    pub fn new(base_url: String, token: String, validation_token: String) -> Self {
        let is_loopback = base_url.contains("127.0.0.1") || base_url.contains("localhost");
        let client = if is_loopback {
            Client::builder()
                .no_proxy()
                .build()
                .unwrap_or_else(|_| Client::new())
        } else {
            Client::new()
        };
        Self {
            client,
            base_url: base_url.trim_end_matches('/').to_string(),
            token,
            validation_token,
        }
    }

    pub async fn create_share(
        &self,
        req: &FuxicoShareRequest,
    ) -> Result<FuxicoShareResponse, Box<dyn std::error::Error + Send + Sync>> {
        let url = format!("{}/api/cafofo/share", self.base_url);
        let mut builder = self.client.post(&url).json(req);
        if !self.token.is_empty() {
            builder = builder.bearer_auth(&self.token);
        }
        if !self.validation_token.is_empty() {
            builder = builder.header("X-Cafofo-Validation-Token", &self.validation_token);
        }

        let resp = builder.send().await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(format!("Fuxico create share failed ({status}): {body}").into());
        }

        let data = resp.json::<FuxicoShareResponse>().await?;
        Ok(data)
    }

    pub async fn revoke_share(
        &self,
        slug: &str,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        let url = format!("{}/api/cafofo/share/{}", self.base_url, slug);
        let mut builder = self.client.delete(&url);
        if !self.token.is_empty() {
            builder = builder.bearer_auth(&self.token);
        }
        if !self.validation_token.is_empty() {
            builder = builder.header("X-Cafofo-Validation-Token", &self.validation_token);
        }

        let resp = builder.send().await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(format!("Fuxico revoke share failed ({status}): {body}").into());
        }

        let data = resp.json::<FuxicoDeleteResponse>().await?;
        Ok(data.success)
    }
}
