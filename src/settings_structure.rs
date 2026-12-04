use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::{settings::Site, settings_drafts::Center};

struct Workshop {
    id: &'static str,
    name: &'static str,
    centers: &'static [&'static str],
}

const SITE_A_WORKSHOPS: &[Workshop] = &[
    Workshop {
        id: "SHOP-A-MACHINING",
        name: "机加工车间",
        centers: &["MACH-01", "MACH-02"],
    },
    Workshop {
        id: "SHOP-A-ASSEMBLY",
        name: "装配车间",
        centers: &["ASM-01", "CELL-A", "CELL-B", "CELL-C"],
    },
    Workshop {
        id: "SHOP-A-QUALITY",
        name: "质量检验车间",
        centers: &["QA-01"],
    },
];

const SITE_B_WORKSHOPS: &[Workshop] = &[Workshop {
    id: "SHOP-B-ASSEMBLY",
    name: "装配车间",
    centers: &["CELL-A", "CELL-B", "CELL-C"],
}];

pub(crate) type Assignments = BTreeMap<String, Option<String>>;

fn workshops(site: Site) -> &'static [Workshop] {
    match site {
        Site::SiteA => SITE_A_WORKSHOPS,
        Site::SiteB => SITE_B_WORKSHOPS,
    }
}

pub(crate) fn contains_workshop(site: Site, id: &str) -> bool {
    workshops(site).iter().any(|workshop| workshop.id == id)
}

pub(crate) fn default_workshop(site: Site, center: &str) -> Option<&'static str> {
    workshops(site)
        .iter()
        .find(|workshop| workshop.centers.contains(&center))
        .map(|workshop| workshop.id)
}

pub(crate) fn assignments(settings: &Value) -> anyhow::Result<Assignments> {
    Ok(settings
        .get("workshop_assignments")
        .map(Assignments::deserialize)
        .transpose()?
        .unwrap_or_default())
}

pub(crate) fn structure(site: Site, settings: &Value) -> anyhow::Result<Value> {
    let (organization_id, organization_name, plant_name) = match site {
        Site::SiteA => ("ORG-A", "西区制造运营", "温哥华工厂"),
        Site::SiteB => ("ORG-B", "东区制造运营", "上海工厂"),
    };
    let workshops = workshops(site);
    let assignments = assignments(settings)?;
    let mut centers = Vec::<Center>::deserialize(&settings["work_centers"])?;
    centers.sort_unstable_by(|a, b| a.work_center.cmp(&b.work_center));

    let mut grouped = (0..workshops.len()).map(|_| Vec::new()).collect::<Vec<_>>();
    let mut unassigned = Vec::new();
    for center in centers {
        let workshop_id = match assignments.get(&center.work_center) {
            Some(workshop) => workshop.as_deref(),
            None => default_workshop(site, &center.work_center),
        };
        let workshop =
            workshop_id.and_then(|id| workshops.iter().position(|workshop| workshop.id == id));
        match workshop {
            Some(index) => grouped[index].push(center),
            None => unassigned.push(center),
        }
    }
    let workshops: Vec<_> = workshops.iter().zip(grouped).map(|(workshop, centers)| {
        json!({"workshop_id":workshop.id,"name":workshop.name,"work_centers":centers})
    }).collect();
    Ok(json!({
        "organization":{"organization_id":organization_id,"name":organization_name},
        "plant":{"site_id":site.id(),"name":plant_name,"workshops":workshops,
            "unassigned_work_centers":unassigned}
    }))
}

pub(crate) fn view(site: Site, mut settings: Value) -> anyhow::Result<Value> {
    settings["site_structure"] = structure(site, &settings)?;
    Ok(settings)
}
