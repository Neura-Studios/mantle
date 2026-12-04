use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::super::roblox_resource_manager::RobloxResource;
use crate::product_creates::PendingProduct;

#[derive(Serialize, Deserialize, Clone)]
pub struct ResourceStateV6 {
    pub environments: BTreeMap<String, Vec<RobloxResource>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) pending_product_creates: BTreeMap<String, BTreeMap<String, PendingProduct>>,
}
