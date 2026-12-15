use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use crate::{production_settings::RunSettings, scenario::identifier};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Topology {
    workshops: Vec<String>,
    #[serde(default)]
    lines: Vec<Line>,
    work_centers: Vec<WorkCenter>,
    #[serde(default)]
    buffers: Vec<Buffer>,
    devices: Vec<Device>,
    #[serde(default)]
    links: Vec<Link>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Line {
    id: String,
    workshop: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct WorkCenter {
    id: String,
    workshop: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    line: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Buffer {
    id: String,
    workshop: String,
    capacity: u32,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Device {
    id: String,
    work_center: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    equipment_type: Option<EquipmentType>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum EquipmentType {
    VerticalMill,
    HorizontalMill,
    Lathe,
    FiveAxisMill,
    AssemblyFixture,
    InspectionBench,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Link {
    from: String,
    to: String,
}

impl Topology {
    pub(crate) fn equipment_list(&self) -> Vec<serde_json::Value> {
        let mut devices = self.devices.iter().collect::<Vec<_>>();
        devices.sort_unstable_by(|left, right| left.id.cmp(&right.id));
        devices
            .iter()
            .map(|device| {
                serde_json::json!({
                    "equipment_id":device.id,"equipment_type":device.equipment_type,
                    "work_center_id":device.work_center
                })
            })
            .collect()
    }

    pub(crate) fn contains_line(&self, id: &str) -> bool {
        self.lines.iter().any(|line| line.id == id)
    }

    pub(crate) fn center_line(&self, center: &str) -> Option<&str> {
        self.work_centers
            .iter()
            .find(|row| row.id == center)?
            .line
            .as_deref()
    }

    pub(crate) fn device_center(&self, id: &str) -> Option<&str> {
        self.devices
            .iter()
            .find(|device| device.id == id)
            .map(|device| device.work_center.as_str())
    }

    pub(crate) fn device_pool(&self) -> BTreeMap<String, BTreeSet<String>> {
        let mut pool = BTreeMap::<String, BTreeSet<String>>::new();
        for device in &self.devices {
            pool.entry(device.work_center.clone())
                .or_default()
                .insert(device.id.clone());
        }
        pool
    }

    pub(crate) fn contains_work_center(&self, id: &str) -> bool {
        self.work_centers.iter().any(|center| center.id == id)
    }

    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            !self.workshops.is_empty(),
            "at least one workshop is required"
        );
        ensure!(
            !self.work_centers.is_empty(),
            "at least one work center is required"
        );
        let workshops = unique_ids("workshop", self.workshops.iter().map(String::as_str))?;

        let mut lines = BTreeMap::new();
        for line in &self.lines {
            ensure!(identifier(&line.id), "invalid line identifier {}", line.id);
            ensure!(
                workshops.contains(line.workshop.as_str()),
                "line {} references unknown workshop {}",
                line.id,
                line.workshop
            );
            ensure!(
                lines
                    .insert(line.id.as_str(), line.workshop.as_str())
                    .is_none(),
                "duplicate line {}",
                line.id
            );
        }

        let centers = unique_ids(
            "work center",
            self.work_centers.iter().map(|center| center.id.as_str()),
        )?;
        for center in &self.work_centers {
            ensure!(
                workshops.contains(center.workshop.as_str()),
                "work center {} references unknown workshop {}",
                center.id,
                center.workshop
            );
            if let Some(line) = &center.line {
                let workshop = lines.get(line.as_str()).ok_or_else(|| {
                    anyhow::anyhow!("work center {} references unknown line {line}", center.id)
                })?;
                ensure!(
                    *workshop == center.workshop,
                    "work center {} uses line {line}, but the line belongs to workshop {workshop}",
                    center.id
                );
            }
        }

        unique_ids(
            "device",
            self.devices.iter().map(|device| device.id.as_str()),
        )?;
        for device in &self.devices {
            ensure!(
                centers.contains(device.work_center.as_str()),
                "device {} references unknown work center {}",
                device.id,
                device.work_center
            );
        }

        let mut nodes = centers;
        for buffer in &self.buffers {
            ensure!(
                identifier(&buffer.id),
                "invalid buffer identifier {}",
                buffer.id
            );
            ensure!(
                nodes.insert(buffer.id.as_str()),
                "duplicate topology node {}",
                buffer.id
            );
            ensure!(
                workshops.contains(buffer.workshop.as_str()),
                "buffer {} references unknown workshop {}",
                buffer.id,
                buffer.workshop
            );
            ensure!(
                buffer.capacity > 0,
                "buffer {} requires positive capacity",
                buffer.id
            );
        }

        let mut links = BTreeSet::new();
        for Link { from, to } in &self.links {
            ensure!(
                nodes.contains(from.as_str()),
                "link references unknown topology node {from}"
            );
            ensure!(
                nodes.contains(to.as_str()),
                "link references unknown topology node {to}"
            );
            ensure!(from != to, "topology node {from} links itself");
            ensure!(links.insert((from, to)), "duplicate link {from} -> {to}");
        }
        Ok(())
    }

    pub(crate) fn matches_site(&self, settings: &RunSettings) -> bool {
        self.work_centers
            .iter()
            .all(|center| settings.has_work_center(&center.id))
    }
}

fn unique_ids<'a>(kind: &str, values: impl Iterator<Item = &'a str>) -> Result<BTreeSet<&'a str>> {
    let mut ids = BTreeSet::new();
    for id in values {
        ensure!(identifier(id), "invalid {kind} identifier {id}");
        ensure!(ids.insert(id), "duplicate {kind} {id}");
    }
    Ok(ids)
}
