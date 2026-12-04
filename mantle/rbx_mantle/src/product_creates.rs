use std::{collections::BTreeSet, path::Path};

use rbx_api::{errors::RobloxApiError, models::AssetId, RobloxApi};
use serde::{Deserialize, Serialize};

use crate::{
    config::StateConfig,
    roblox_resource_manager::ProductInputs,
    state::{save_state, ResourceStateVLatest},
};

#[derive(Serialize, Deserialize, Clone)]
pub(crate) struct PendingProduct {
    universe: AssetId,
    product: ProductInputs,
}

pub(crate) struct ProductCreates {
    config: StateConfig,
    environment: String,
    checkpoint: ResourceStateVLatest,
    resolved: BTreeSet<String>,
}

impl ProductCreates {
    pub fn new(config: StateConfig, environment: String, checkpoint: ResourceStateVLatest) -> Self {
        Self {
            config,
            environment,
            checkpoint,
            resolved: BTreeSet::new(),
        }
    }

    pub fn finish(mut self, state: &mut ResourceStateVLatest) {
        // Only forget confirmed creates when their graph outputs are saved alongside the journal.
        if let Some(entries) = self
            .checkpoint
            .pending_product_creates
            .get_mut(&self.environment)
        {
            entries.retain(|id, _| !self.resolved.contains(id));
            if entries.is_empty() {
                self.checkpoint
                    .pending_product_creates
                    .remove(&self.environment);
            }
        }
        state.pending_product_creates = self.checkpoint.pending_product_creates;
    }

    pub async fn create(
        &mut self,
        api: &RobloxApi,
        path: &Path,
        id: &str,
        universe: AssetId,
        inputs: ProductInputs,
    ) -> Result<AssetId, String> {
        let entries = self
            .checkpoint
            .pending_product_creates
            .entry(self.environment.clone())
            .or_default();
        if let Some(pending) = entries.get(id) {
            if pending.universe != universe || pending.product != inputs {
                return Err(format!("{id} has an unresolved create with different inputs. Reconcile the original product before changing it."));
            }
            let product_id = reconcile(api, id, universe, &inputs).await?;
            self.resolved.insert(id.to_owned());
            return Ok(product_id);
        }
        if entries
            .values()
            .any(|p| p.universe == universe && p.product.name == inputs.name)
        {
            return Err(format!(
                "Another resource already requested developer product {:?} in universe {universe}.",
                inputs.name
            ));
        }
        // Never claim a pre-existing, unmanaged product during timeout recovery.
        let products = api.get_all_developer_products(universe).await?;
        if products.iter().any(|p| p.name == inputs.name) {
            return Err(format!("Developer product {:?} already exists in universe {universe}. Import or reconcile it before creating {id}.", inputs.name));
        }
        entries.insert(
            id.to_owned(),
            PendingProduct {
                universe,
                product: inputs.clone(),
            },
        );
        // The next run may be on a different runner. Persist before POST, not after a timeout.
        if let Err(error) = save_state(path, &self.config, &self.checkpoint).await {
            self.checkpoint
                .pending_product_creates
                .get_mut(&self.environment)
                .unwrap()
                .remove(id);
            return Err(format!(
                "Could not checkpoint {id}; no create sent: {error}"
            ));
        }
        match api
            .create_developer_product(
                universe,
                inputs.name.clone(),
                inputs.price,
                inputs.description.clone(),
            )
            .await
        {
            Ok(product) => {
                self.resolved.insert(id.to_owned());
                Ok(product.product_id)
            }
            Err(RobloxApiError::Roblox {
                status_code,
                reason,
            }) if status_code.is_client_error() && status_code.as_u16() != 408 => {
                // Rejected, not ambiguous. The next deployment may try again.
                self.checkpoint
                    .pending_product_creates
                    .get_mut(&self.environment)
                    .unwrap()
                    .remove(id);
                Err(format!("Roblox rejected {id} ({status_code}): {reason}"))
            }
            Err(error) => {
                log::warn!("No confirmed create response for {id}: {error}. Checking Roblox without repeating the POST.");
                let product_id = reconcile(api, id, universe, &inputs).await?;
                self.resolved.insert(id.to_owned());
                Ok(product_id)
            }
        }
    }
}

async fn reconcile(
    api: &RobloxApi,
    id: &str,
    universe: AssetId,
    inputs: &ProductInputs,
) -> Result<AssetId, String> {
    let products = api
        .get_all_developer_products(universe)
        .await
        .map_err(|e| format!("Could not reconcile {id}: {e}. No create was retried."))?;
    let mut named = products.iter().filter(|p| p.name == inputs.name);
    if let (Some(product), None) = (named.next(), named.next()) {
        if product.description == inputs.description
            && product.price_information.default_price_in_robux == Some(inputs.price)
        {
            return Ok(product.product_id);
        }
    }
    Err(format!("Create outcome unknown for {id} ({:?}, universe {universe}). No second POST was sent. Rerun to check again or reconcile the pending product in Mantle state manually.", inputs.name))
}
