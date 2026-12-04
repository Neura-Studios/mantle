use std::{
    future::Future,
    time::{Duration, SystemTime},
};

use rbx_auth::CsrfTokenRequestError;
use reqwest::{header::RETRY_AFTER, RequestBuilder, Response, StatusCode};
use tokio::{
    sync::Mutex,
    time::{sleep_until, Instant},
};

use crate::RobloxApi;

pub(super) struct Lane {
    next: Mutex<Instant>,
    interval: Duration,
}

impl Lane {
    fn new(interval: Duration) -> Self {
        Self {
            next: Mutex::new(Instant::now()),
            interval,
        }
    }

    async fn wait(&self) {
        loop {
            let mut next = self.next.lock().await;
            let now = Instant::now();
            if now >= *next {
                *next = now + self.interval;
                return;
            }
            let deadline = *next;
            drop(next);
            // Recheck after sleeping: another response may have extended the cooldown.
            sleep_until(deadline).await;
        }
    }
}

pub(crate) struct ProductLimits {
    pub(super) reads: Lane,
    pub(super) writes: Lane,
}

impl Default for ProductLimits {
    fn default() -> Self {
        Self {
            reads: Lane::new(Duration::from_millis(100)),
            writes: Lane::new(Duration::from_millis(334)),
        }
    }
}

fn retry_after(response: &Response) -> Option<Duration> {
    let value = response.headers().get(RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let deadline = httpdate::parse_http_date(value).ok()?;
    Some(
        deadline
            .duration_since(SystemTime::now())
            .unwrap_or_default(),
    )
}

impl RobloxApi {
    pub(super) async fn product_request<F, Fut>(
        &self,
        lane: &Lane,
        request: F,
    ) -> Result<Response, CsrfTokenRequestError>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = anyhow::Result<RequestBuilder>>,
    {
        const MAX_RETRIES: u32 = 5;
        for attempt in 0..=MAX_RETRIES {
            let response = self
                .csrf_token_store
                .send_request(|| async {
                    let builder = request().await?;
                    // Inside the factory so a CSRF challenge replay is paced too.
                    lane.wait().await;
                    Ok(builder)
                })
                .await?;
            if response.status() != StatusCode::TOO_MANY_REQUESTS {
                return Ok(response);
            }
            let delay = retry_after(&response).unwrap_or_else(|| Duration::from_secs(1 << attempt));
            let mut next = lane.next.lock().await;
            if let Some(deadline) = Instant::now().checked_add(delay) {
                *next = (*next).max(deadline);
            } else {
                return Ok(response);
            }
            if attempt == MAX_RETRIES {
                return Ok(response);
            }
            log::warn!(
                "Developer product rate limited; retrying after {:?} ({}/{})",
                delay,
                attempt + 1,
                MAX_RETRIES
            );
        }
        unreachable!()
    }
}
