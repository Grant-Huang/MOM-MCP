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

pub(crate) fn view(site: Site, mut settings: Value) -> anyhow::Result<Value> {
    let (organization_id, organization_name, plant_name, workshops) = match site {
        Site::SiteA => ("ORG-A", "西区制造运营", "温哥华工厂", SITE_A_WORKSHOPS),
        Site::SiteB => ("ORG-B", "东区制造运营", "上海工厂", SITE_B_WORKSHOPS),
    };
    let mut centers = Vec::<Center>::deserialize(&settings["work_centers"])?;
    centers.sort_unstable_by(|a, b| a.work_center.cmp(&b.work_center));

    let mut grouped = (0..workshops.len()).map(|_| Vec::new()).collect::<Vec<_>>();
    let mut unassigned = Vec::new();
    for center in centers {
        let workshop = workshops
            .iter()
            .position(|workshop| workshop.centers.contains(&center.work_center.as_str()));
        match workshop {
            Some(index) => grouped[index].push(center),
            None => unassigned.push(center),
        }
    }
    let workshops: Vec<_> = workshops.iter().zip(grouped).map(|(workshop, centers)| {
        json!({"workshop_id":workshop.id,"name":workshop.name,"work_centers":centers})
    }).collect();
    settings["site_structure"] = json!({
        "organization":{"organization_id":organization_id,"name":organization_name},
        "plant":{"site_id":site.id(),"name":plant_name,"workshops":workshops,
            "unassigned_work_centers":unassigned}
    });
    Ok(settings)
}
