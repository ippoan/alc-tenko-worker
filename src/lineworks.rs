//! [`tenko::phone_calls::PhoneOwners`] の Workers での実装: Service Binding `ALC_LINEWORKS` の Fetcher
//! (ippoan/alc-carins-worker の `src/lineworks.rs` と同じ、要る 1 本だけの形。Fetcher と future は JS の値で `Send` でないので、
//! `worker::send` の `SendWrapper`・`SendFuture` で包む。Workers は単一 thread)。
//!
//! エラーは段の固定の語だけ (ランタイムの生のエラー文・番号・本文はログに出さない)。
//! このファイルは wasm 専用で、CI のテストと coverage の gate の外 (確かめるのは本番の実物)。

use futures_util::future::BoxFuture;
use tenko::phone_calls::{PhoneOwners, BY_PHONE_PATH};
use wasm_bindgen::JsValue;
use worker::send::{SendFuture, SendWrapper};
use worker::{Fetcher, Headers, Method, Request, RequestInit};

/// URL の host は名目の値 (Service Binding は host で経路が決まらない)
const NOMINAL_ORIGIN: &str = "https://service-binding";

/// 応答の本文の上限 (超えたら読めない = `body`)
const BODY_LIMIT: usize = 1024 * 1024;

pub struct LineworksBinding(SendWrapper<Fetcher>);

impl LineworksBinding {
    pub fn new(fetcher: Fetcher) -> Self {
        Self(SendWrapper::new(fetcher))
    }
}

impl PhoneOwners for LineworksBinding {
    fn post(
        &self,
        tenant_id: String,
        body: String,
    ) -> BoxFuture<'_, Result<(u16, Vec<u8>), &'static str>> {
        Box::pin(SendFuture::new(async move {
            let headers = Headers::new();
            for (k, v) in [
                ("Content-Type", "application/json"),
                ("X-Tenant-ID", &tenant_id),
            ] {
                headers.set(k, v).map_err(|_| "headers")?;
            }
            let mut init = RequestInit::new();
            init.with_method(Method::Post)
                .with_headers(headers)
                .with_body(Some(JsValue::from_str(&body)));
            let request =
                Request::new_with_init(&format!("{NOMINAL_ORIGIN}{BY_PHONE_PATH}"), &init)
                    .map_err(|_| "request")?;
            let resp = self.0.fetch_request(request).await.map_err(|_| "fetch")?;
            let status = resp.status().as_u16();
            let body = axum::body::to_bytes(axum::body::Body::new(resp.into_body()), BODY_LIMIT)
                .await
                .map_err(|_| "body")?;
            Ok((status, body.to_vec()))
        }))
    }
}
