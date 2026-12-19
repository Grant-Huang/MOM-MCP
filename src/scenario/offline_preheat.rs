use super::*;
use crate::{mes, simulation::committed_good_quantity};

const HOUR: u64 = 60;
const DAY: u64 = 24 * HOUR;
const FORMAT: u32 = 1;

#[derive(clap::Args)]
pub(crate) struct Args {
    #[arg(long)]
    db: PathBuf,
    #[arg(long)]
    scenario: String,
    #[arg(long)]
    seed: u64,
    /// End of the complete run, in virtual minutes.
    #[arg(long)]
    end: u64,
    /// Last hourly point. Sample every minute after this boundary.
    #[arg(long)]
    fine_after: u64,
    /// Expected committed minute before this transaction.
    #[arg(long)]
    from: u64,
    /// Commit one segment of up to seven virtual days.
    #[arg(long)]
    until: u64,
    #[command(flatten)]
    production: production_settings::ProductionArgs,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Profile {
    scenario: String,
    seed: u64,
    end: u64,
    fine_after: u64,
}

#[derive(Serialize, Deserialize)]
struct Checkpoint {
    format: u32,
    profile: Profile,
    fingerprint: String,
    run: String,
    settings: RunSettings,
    timeline: mom_des::Timeline,
    last_repair: u64,
    good_parts: u64,
    business_cursor: i64,
}

#[derive(Serialize)]
struct Point {
    minute: u64,
    event_cursor: usize,
    business_cursor: i64,
    #[serde(flatten)]
    mes: Value,
    equipment_wear: f64,
    pending_events: usize,
    cumulative_good_parts: u64,
}

// The database belongs to this local runner. The live scenario interfaces load
// neither its checkpoints nor its event archive.
pub(crate) fn advance(args: Args) -> anyhow::Result<String> {
    let profile = Profile {
        scenario: args.scenario,
        seed: args.seed,
        end: args.end,
        fine_after: args.fine_after,
    };
    anyhow::ensure!(
        args.from < args.until
            && args.until <= profile.end
            && profile.end <= 90 * DAY
            && args.until - args.from <= mom_des::MAX_STEP_MINUTES
            && profile.fine_after <= profile.end
            && profile.fine_after.is_multiple_of(HOUR),
        "invalid offline segment or sampling boundary"
    );
    let source = args
        .production
        .source()
        .ok_or_else(|| anyhow::anyhow!("production settings required"))?;
    let store = Scenarios::new(args.db, None)?;
    let mut connection = store.connect()?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS offline_preheat_checkpoint (
            id INTEGER PRIMARY KEY CHECK(id=1), state TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS offline_preheat_segments (
            start INTEGER PRIMARY KEY, end INTEGER NOT NULL UNIQUE,
            events TEXT NOT NULL, points TEXT NOT NULL, receipt TEXT NOT NULL
         );",
    )?;
    let saved: Option<String> = tx
        .query_row(
            "SELECT state FROM offline_preheat_checkpoint WHERE id=1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    let definition: String = tx.query_row(
        "SELECT definition FROM scenario_definitions WHERE id=?1 AND version=1",
        [&profile.scenario],
        |row| row.get(0),
    )?;
    let mut definition: Definition = serde_json::from_str(&definition)?;
    anyhow::ensure!(
        definition.equipment_facts.is_none(),
        "equipment facts require the committed minute workflow"
    );
    let setup = definition
        .manufacturing
        .as_mut()
        .filter(|setup| {
            setup.auto_start_arrivals
                && setup.equipment_events
                && setup.automatic_inspection.is_some()
        })
        .ok_or_else(|| {
            anyhow::anyhow!("offline preheat requires timed manufacturing and maintenance")
        })?;
    anyhow::ensure!(
        definition.model == mom_model_cnc::ID
            && definition.model_version == mom_model_cnc::VERSION
            && definition.order_arrival_template.is_some()
            && definition
                .capabilities
                .contains(&Action::RequestMaintenance)
            && definition.assembly.is_none(),
        "offline preheat requires the timed CNC manufacturing profile"
    );
    setup.devices_by_center = definition
        .production_flow
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("offline production topology required"))?
        .device_pool();
    setup.equipment_asset = definition
        .model_parameters
        .get("asset")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let parameters = simulation::effective_model_parameters(
        &definition.model,
        definition.model_version,
        &definition.model_parameters,
    )
    .map_err(anyhow::Error::msg)?;
    let model = mom_model_cnc::Cnc::load(parameters.clone()).map_err(anyhow::Error::msg)?;
    let model =
        crate::warehouse_calendar::Scheduled::new(&model, definition.warehouse_calendar.clone());
    let fingerprint = |settings: &RunSettings| -> anyhow::Result<String> {
        let factory = definition.factory_fingerprint(parameters.clone(), Some(settings))?;
        let input = serde_json::to_vec(&(FORMAT, &profile, factory))?;
        Ok(digest(input))
    };
    let mut current = if let Some(saved) = saved {
        let current: Checkpoint = serde_json::from_str(&saved)?;
        anyhow::ensure!(
            current.format == FORMAT
                && current.profile == profile
                && current.settings.site() == source.site.id()
                && current.fingerprint == fingerprint(&current.settings)?,
            "offline checkpoint configuration mismatch"
        );
        current
    } else {
        anyhow::ensure!(
            args.from == 0,
            "initial offline checkpoint must start at zero"
        );
        anyhow::ensure!(
            tx.query_row("SELECT count(*) FROM scenario_runs", [], |row| row
                .get::<_, i64>(0))?
                == 0,
            "use a dedicated empty run database for offline preheat"
        );
        anyhow::ensure!(
            source.derived_from.is_none(),
            "a derived run requires its source run in the same database; use open_scenario"
        );
        let settings = source.snapshot()?;
        anyhow::ensure!(
            definition
                .production_flow
                .as_ref()
                .is_some_and(|topology| topology.matches_site(&settings)),
            "offline topology does not match the site"
        );
        let factory = definition.factory_fingerprint(parameters.clone(), Some(&settings))?;
        let run = insert_empty_run(
            &tx,
            &profile.scenario,
            1,
            &profile.seed.to_string(),
            Some(&settings),
            &factory,
        )?;
        tx.execute("UPDATE scenario_runs SET closed=1 WHERE id=?1", [&run])?;
        Checkpoint {
            format: FORMAT,
            fingerprint: fingerprint(&settings)?,
            timeline: mom_des::Timeline::new(profile.seed, &definition.event_rules, &model)
                .map_err(anyhow::Error::msg)?,
            profile,
            run,
            settings,
            last_repair: 0,
            good_parts: 0,
            business_cursor: 0,
        }
    };
    if let Some(receipt) = tx
        .query_row(
            "SELECT receipt FROM offline_preheat_segments WHERE start=?1 AND end=?2",
            params![args.from as i64, args.until as i64],
            |row| row.get::<_, String>(0),
        )
        .optional()?
    {
        // Preserve the original receipt bytes, including floating-point representations.
        return Ok(receipt);
    }
    anyhow::ensure!(
        current.timeline.clock == args.from
            && current.timeline.events.is_empty()
            && business_cursor(&tx, &current.run)? == current.business_cursor,
        "offline checkpoint watermark mismatch"
    );
    {
        let mut query = tx.prepare("SELECT id FROM scenario_created_orders WHERE run=?1")?;
        for order in query.query_map([&current.run], |row| row.get::<_, String>(0))? {
            definition.work_orders.push(order?);
        }
    }
    let mut state = Simulation::from_offline_checkpoint(current.timeline);
    let mut points = run_segment(
        &tx,
        &mut definition,
        &model,
        &current.settings,
        &current.run,
        &current.profile,
        args.until,
        &mut state,
        &mut current.last_repair,
        &mut current.good_parts,
    )?;
    current.timeline = state.timeline;
    let events = current.timeline.archive_events();
    current.business_cursor = business_cursor(&tx, &current.run)?;
    let boundary = serde_json::to_value(points.last())?;
    if args.until < current.profile.fine_after && !args.until.is_multiple_of(HOUR) {
        points.pop();
    }
    let receipt = json!({
        "timeline_digest": digest(serde_json::to_vec(&current.timeline)?),
        "checkpoint_fingerprint": current.fingerprint,
        "committed_minute": current.timeline.clock,
        "event_cursor": current.timeline.event_cursor(),
        "business_cursor": current.business_cursor,
        "event_count": events.len(),
        "point_count": points.len(),
        "boundary": boundary,
    })
    .to_string();
    tx.execute(
        "INSERT INTO offline_preheat_segments VALUES (?1,?2,?3,?4,?5)",
        params![
            args.from as i64,
            args.until as i64,
            serde_json::to_string(&events)?,
            serde_json::to_string(&points)?,
            receipt
        ],
    )?;
    tx.execute(
        "INSERT INTO offline_preheat_checkpoint VALUES (1,?1)
         ON CONFLICT(id) DO UPDATE SET state=excluded.state",
        [serde_json::to_string(&current)?],
    )?;
    tx.commit()?;
    Ok(receipt)
}

fn digest(content: Vec<u8>) -> String {
    Sha256::digest(content)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn business_cursor(tx: &Transaction<'_>, run: &str) -> rusqlite::Result<i64> {
    tx.query_row(
        "SELECT cursor FROM scenario_runs WHERE id=?1",
        [run],
        |row| row.get(0),
    )
}

#[allow(clippy::too_many_arguments)]
fn run_segment(
    tx: &Transaction<'_>,
    definition: &mut Definition,
    model: &crate::warehouse_calendar::Scheduled<&mom_model_cnc::Cnc>,
    settings: &RunSettings,
    run: &str,
    profile: &Profile,
    end: u64,
    state: &mut Simulation,
    last_repair: &mut u64,
    good_parts: &mut u64,
) -> anyhow::Result<Vec<Point>> {
    let setup = definition.manufacturing.clone().expect("validated setup");
    let template = definition
        .order_arrival_template
        .clone()
        .expect("validated arrivals");
    let mut mes_state = mes::preheat_state(tx, run, &setup, &definition.work_orders)?;
    let mut cursor = business_cursor(tx, run)?;
    let mut points = Vec::new();
    while state.timeline.clock < end {
        let clock = state.timeline.clock;
        let next_sample = if clock < profile.fine_after {
            (clock / HOUR + 1) * HOUR
        } else {
            clock + 1
        };
        // Without stock or active timers nothing can change until a queued event.
        let minute = if mes_state.idle_without_material {
            next_sample.min(end).min(
                state
                    .timeline
                    .next_event_minute()
                    .unwrap_or(end)
                    .max(clock + 1),
            )
        } else {
            clock + 1
        };
        let after = state.timeline.events.len();
        let stop = state
            .execute(
                Command::Advance {
                    repetitions: 1,
                    event_budget: mom_des::MAX_STEP_EVENTS,
                    minutes: Some(minute - clock),
                    advance_idle: true,
                    machining_completions: Vec::new(),
                    assembly_completions: Vec::new(),
                    inspection_completions: Vec::new(),
                    quality_facts: Vec::new(),
                    work_order_stages: Vec::new(),
                    equipment: None,
                },
                &definition.event_rules,
                model,
            )
            .map_err(anyhow::Error::msg)?;
        anyhow::ensure!(
            state.timeline.clock == minute && matches!(stop, "time_budget" | "queue_empty"),
            "offline advance stopped at {}: {stop}",
            state.timeline.clock
        );
        let events = &state.timeline.events[after..];
        if definition.warehouse_plan.is_some() {
            crate::warehouse::begin_postings(tx, run, minute)?;
            crate::warehouse::project_events(
                tx,
                run,
                events,
                minute,
                settings.default_receipt_inspection(),
            )?;
        }

        project_order_arrivals(tx, run, &template, &mut definition.work_orders, events)?;
        crate::mes::project_receipts(tx, run, &setup, &definition.work_orders, events)?;
        let repair = events
            .iter()
            .any(|event| event.kind == "cnc_equipment_stopped");
        if repair
            || events
                .iter()
                .any(|event| event.kind == "cnc_repair_completed")
        {
            crate::mes::project_equipment(tx, run, &setup, &definition.work_orders, events)?;
        }
        if let Some(event) = events
            .iter()
            .rev()
            .find(|event| event.kind == "cnc_repair_completed")
        {
            *last_repair = event.minute;
        }
        // Deposits take effect before manufacturing for this minute.
        if !mes_state.idle_without_material
            || events.iter().any(|event| event.kind == "receipt_arrival")
        {
            definition
                .project_timed_operations(tx, run, Some(settings), minute as i64, state)?
                .map_err(anyhow::Error::msg)?;
        }
        for event in state.timeline.events[after..].iter() {
            *good_parts += committed_good_quantity(event)?;
        }
        if definition.warehouse_plan.is_some() {
            crate::warehouse::finish_postings(tx, run)?;
        }
        state.compact_host_minute();
        if repair && minute < profile.end {
            mes::request_maintenance(tx, run, &setup, &definition.work_orders)?
                .map_err(anyhow::Error::msg)?;
            state
                .execute(
                    Command::Intervene {
                        action: "maintenance".into(),
                    },
                    &definition.event_rules,
                    model,
                )
                .map_err(anyhow::Error::msg)?;
            tx.execute(
                "UPDATE scenario_runs SET cursor=cursor+1 WHERE id=?1",
                [run],
            )?;
        }
        if !mes_state.idle_without_material || state.timeline.events.len() > after {
            mes_state = mes::preheat_state(tx, run, &setup, &definition.work_orders)?;
            cursor = business_cursor(tx, run)?;
        }
        if minute == next_sample || minute == end {
            points.push(Point {
                minute,
                event_cursor: state.timeline.event_cursor(),
                business_cursor: cursor,
                mes: serde_json::to_value(&mes_state)?,
                equipment_wear: model.base.modeled_wear(minute - *last_repair),
                pending_events: state.timeline.pending_count(),
                cumulative_good_parts: *good_parts,
            });
        }
    }
    Ok(points)
}
