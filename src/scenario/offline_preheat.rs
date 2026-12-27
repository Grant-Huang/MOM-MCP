use super::*;
use crate::{mes, simulation::committed_good_quantity};

const HOUR: u64 = 60;
const DAY: u64 = 24 * HOUR;
const FORMAT: u32 = 1;

#[derive(clap::Args)]
pub(crate) struct ContinueArgs {
    #[arg(long)]
    db: PathBuf,
    #[arg(long)]
    scenario: String,
    #[arg(long)]
    seed: u64,
    #[command(flatten)]
    production: production_settings::ProductionArgs,
}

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
    /// Abort this transaction on overflow. Retry from the same minute with a shorter segment.
    #[arg(long, default_value_t = 10_000, value_parser = clap::value_parser!(u64).range(1..=10_000))]
    max_segment_events: u64,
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
    equipment: Option<Monitor>,
    work_order_stages: Option<crate::work_order_stage_facts::Monitor>,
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
         CREATE TABLE IF NOT EXISTS offline_preheat_integrity (
            id INTEGER PRIMARY KEY CHECK(id=1), digest TEXT NOT NULL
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
    // Equipment monitors observe every minute, even when the material queue is idle.
    let components = definition.equipment_facts.is_some();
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
        let seal: Option<String> = tx
            .query_row(
                "SELECT digest FROM offline_preheat_integrity WHERE id=1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        anyhow::ensure!(
            seal.is_some() && seal == Some(integrity(&tx, &current.run, &saved)?),
            "offline checkpoint or archive damaged or unsealed"
        );
        anyhow::ensure!(
            current.format == FORMAT
                && current.profile == profile
                && current.settings.site() == source.site.id()
                && current.equipment.is_some() == components
                && current.timeline.events.is_empty()
                && business_cursor(&tx, &current.run)? == current.business_cursor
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
            equipment: None,
            work_order_stages: None,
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
    state.equipment = current.equipment;
    state.work_order_stages = current.work_order_stages;
    let mut points = run_segment(
        &tx,
        &mut definition,
        &model,
        &current.settings,
        &current.run,
        &current.profile,
        args.until,
        args.max_segment_events,
        &mut state,
        &mut current.last_repair,
        &mut current.good_parts,
    )?;
    current.equipment = state.equipment;
    current.work_order_stages = state.work_order_stages;
    current.timeline = state.timeline;
    let events = current.timeline.archive_events();
    current.business_cursor = business_cursor(&tx, &current.run)?;
    let boundary = serde_json::to_value(points.last())?;
    if args.until < current.profile.fine_after && !args.until.is_multiple_of(HOUR) {
        points.pop();
    }
    let mut projections = BTreeMap::new();
    for stage in super::minute_commit::ORDER {
        let enabled = match stage {
            "warehouse_events" | "warehouse_finish" => definition.warehouse_plan.is_some(),
            "assembly_receipt" => definition.assembly.is_some(),
            _ => true,
        };
        if enabled {
            projections.insert(stage, current.timeline.clock);
        }
    }
    let receipt = json!({
        "checkpoint_contract": "offline_resume@1",
        "projection_minutes": projections,
        "minute_workflow": minute_only(&definition),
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
    let saved = serde_json::to_string(&current)?;
    tx.execute(
        "INSERT INTO offline_preheat_integrity VALUES (1,?1)
         ON CONFLICT(id) DO UPDATE SET digest=excluded.digest",
        [integrity(&tx, &current.run, &saved)?],
    )?;
    tx.execute(
        "INSERT INTO offline_preheat_checkpoint VALUES (1,?1)
         ON CONFLICT(id) DO UPDATE SET state=excluded.state",
        [saved],
    )?;
    tx.commit()?;
    Ok(receipt)
}

#[derive(clap::Args)]
pub(crate) struct HistoryArgs {
    #[arg(long)]
    db: PathBuf,
    /// Return events after this cumulative cursor.
    #[arg(long, default_value_t = 0)]
    after: usize,
    #[arg(long, default_value_t = 20)]
    limit: usize,
}

fn archived_events(tx: &Transaction<'_>) -> anyhow::Result<Vec<mom_des::Event>> {
    let mut archived = Vec::new();
    let mut previous_end = 0;
    let mut query =
        tx.prepare("SELECT start, end, events FROM offline_preheat_segments ORDER BY start")?;
    for row in query.query_map([], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, String>(2)?,
        ))
    })? {
        let (start, end, raw) = row?;
        anyhow::ensure!(start == previous_end, "offline archive windows do not meet");
        let events: Vec<mom_des::Event> = serde_json::from_str(&raw)?;
        archived.extend(events);
        previous_end = end;
    }
    anyhow::ensure!(
        archived
            .iter()
            .enumerate()
            .all(|(index, event)| event.cursor == index + 1),
        "offline archive lost or repeated an event cursor"
    );
    Ok(archived)
}

/// Page the archived event history by cumulative cursor.
/// Sampling grain does not remove events from this archive.
pub(crate) fn history(args: HistoryArgs) -> anyhow::Result<String> {
    anyhow::ensure!(
        (1..=1000).contains(&args.limit),
        "history limit must be between 1 and 1000"
    );
    let store = Scenarios::new(args.db, None)?;
    let connection = store.connect()?;
    let tx = connection.unchecked_transaction()?;
    let events = archived_events(&tx)?;
    anyhow::ensure!(
        args.after <= events.len(),
        "history cursor is past the archive"
    );
    let page: Vec<_> = events.iter().skip(args.after).take(args.limit).collect();
    let cursor = page.last().map_or(args.after, |event| event.cursor);
    Ok(json!({
        "ok": true,
        "events": page,
        "event_cursor": cursor,
        "has_more": cursor < events.len(),
        "archived_events": events.len(),
    })
    .to_string())
}

fn checkpoint_fingerprint(
    definition: &Definition,
    profile: &Profile,
    settings: &RunSettings,
) -> anyhow::Result<String> {
    let parameters = simulation::effective_model_parameters(
        &definition.model,
        definition.model_version,
        &definition.model_parameters,
    )
    .map_err(anyhow::Error::msg)?;
    let factory = definition.factory_fingerprint(parameters, Some(settings))?;
    Ok(digest(serde_json::to_vec(&(FORMAT, profile, factory))?))
}

/// Reopen a completed offline checkpoint as a runnable minute workflow.
/// Intermediate checkpoints stay offline and are not snapshots.
pub(crate) fn continue_run(args: ContinueArgs) -> anyhow::Result<String> {
    let source = args
        .production
        .source()
        .ok_or_else(|| anyhow::anyhow!("production settings required"))?;
    let settings = source.snapshot()?;
    let store = Scenarios::new(args.db.clone(), None)?;
    let mut connection = store.connect()?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS offline_preheat_continuations (
            id INTEGER PRIMARY KEY CHECK(id=1), receipt TEXT NOT NULL
         );",
    )?;
    let saved: String = tx.query_row(
        "SELECT state FROM offline_preheat_checkpoint WHERE id=1",
        [],
        |row| row.get(0),
    )?;
    let mut checkpoint: Checkpoint = serde_json::from_str(&saved)?;
    let definition: Definition = serde_json::from_str(&tx.query_row(
        "SELECT definition FROM scenario_definitions WHERE id=?1 AND version=1",
        [&checkpoint.profile.scenario],
        |row| row.get::<_, String>(0),
    )?)?;
    anyhow::ensure!(
        checkpoint.format == FORMAT
            && checkpoint.profile.scenario == args.scenario
            && checkpoint.profile.seed == args.seed
            && checkpoint.settings.site() == source.site.id()
            && checkpoint.settings.site() == settings.site()
            && checkpoint.fingerprint
                == checkpoint_fingerprint(&definition, &checkpoint.profile, &settings)?
            && definition.model == mom_model_cnc::ID
            && definition.model_version == mom_model_cnc::VERSION,
        "offline continuation requires the completed checkpoint for this scenario, seed and model"
    );
    if let Some(receipt) = tx
        .query_row(
            "SELECT receipt FROM offline_preheat_continuations WHERE id=1",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()?
    {
        return Ok(receipt);
    }
    let seal: String = tx.query_row(
        "SELECT digest FROM offline_preheat_integrity WHERE id=1",
        [],
        |row| row.get(0),
    )?;
    anyhow::ensure!(
        seal == integrity(&tx, &checkpoint.run, &saved)?,
        "offline checkpoint or archive damaged"
    );
    let last_end: i64 = tx.query_row(
        "SELECT COALESCE(MAX(end), -1) FROM offline_preheat_segments",
        [],
        |row| row.get(0),
    )?;
    anyhow::ensure!(
        checkpoint.timeline.clock == checkpoint.profile.end
            && last_end == checkpoint.profile.end as i64
            && checkpoint.timeline.events.is_empty()
            && business_cursor(&tx, &checkpoint.run)? == checkpoint.business_cursor,
        "offline continuation requires the completed checkpoint watermark"
    );
    let archived = archived_events(&tx)?;
    anyhow::ensure!(
        archived.len() == checkpoint.timeline.event_cursor(),
        "offline archive does not match the checkpoint cursor"
    );
    checkpoint
        .timeline
        .restore_archived_events(archived)
        .map_err(anyhow::Error::msg)?;
    let mut state = Simulation::from_offline_checkpoint(checkpoint.timeline);
    state.equipment = checkpoint.equipment;
    state.work_order_stages = checkpoint.work_order_stages;
    let event_cursor = state.timeline.event_cursor();
    tx.execute(
        "INSERT INTO des_runs (run,state) VALUES (?1,?2)
         ON CONFLICT(run) DO UPDATE SET state=excluded.state",
        params![checkpoint.run, serde_json::to_string(&state)?],
    )?;
    tx.execute(
        "UPDATE scenario_runs SET closed=0 WHERE id=?1",
        [&checkpoint.run],
    )?;
    let receipt = json!({
        "ok": true,
        "run_id": checkpoint.run,
        "committed_minute": state.timeline.clock,
        "event_cursor": event_cursor,
        "business_cursor": checkpoint.business_cursor,
        "continued": true,
    })
    .to_string();
    tx.execute(
        "INSERT INTO offline_preheat_continuations VALUES (1,?1)",
        [&receipt],
    )?;
    tx.commit()?;
    Ok(receipt)
}

// Covers each segment and the mutable business projections in the same SQLite
// transaction. This is corruption detection, not authentication of foreign files.
fn integrity(tx: &Transaction<'_>, run: &str, saved: &str) -> anyhow::Result<String> {
    let mut hash = Sha256::new();
    hash.update(Sha256::digest(saved.as_bytes()));
    let mut query = tx.prepare(
        "SELECT start,end,events,points,receipt FROM offline_preheat_segments ORDER BY start",
    )?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        for index in 0..2 {
            hash.update(row.get::<_, i64>(index)?.to_le_bytes());
        }
        for index in 2..5 {
            hash.update(Sha256::digest(row.get_ref(index)?.as_bytes()?));
        }
    }
    hash.update(run_snapshots::projection_digest(tx, run)?);
    Ok(hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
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

fn minute_only(definition: &Definition) -> bool {
    definition.equipment_facts.is_some()
        || definition.work_order_stages == Some(true)
        || definition.warehouse_plan.is_some()
        || definition.warehouse_calendar.is_some()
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
    max_segment_events: u64,
    state: &mut Simulation,
    last_repair: &mut u64,
    good_parts: &mut u64,
) -> anyhow::Result<Vec<Point>> {
    let setup = definition.manufacturing.clone().expect("validated setup");
    let mut mes_state = mes::preheat_state(tx, run, &setup, &definition.work_orders)?;
    let mut cursor = business_cursor(tx, run)?;
    let mut points = Vec::new();
    let components = definition.equipment_facts.is_some();
    let minute_only = minute_only(definition);
    while state.timeline.clock < end {
        let clock = state.timeline.clock;
        let next_sample = if clock < profile.fine_after {
            (clock / HOUR + 1) * HOUR
        } else {
            clock + 1
        };
        // Without stock or active timers nothing can change until a queued event.
        let minute = if !minute_only && mes_state.idle_without_material {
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
        let equipment = if let Some(config) = &definition.equipment_facts {
            let previous = definition.equipment_calendar(Some(settings), clock)?;
            let calendar = definition.equipment_calendar(Some(settings), minute)?;
            let first = state.equipment.is_none();
            let monitor = state
                .equipment
                .get_or_insert_with(|| Monitor::new(config.clone()));
            let setup = definition.manufacturing.as_mut().expect("validated setup");
            setup.unavailable_devices = monitor.unavailable(clock, &previous);
            let initial = if first {
                Some(Frame {
                    calendar: previous,
                    activity: mes::equipment_activity(
                        tx,
                        run,
                        setup,
                        &definition.work_orders,
                        config,
                        clock,
                    )?,
                })
            } else {
                None
            };
            Some(Minute {
                initial,
                current: Frame {
                    calendar,
                    activity: BTreeMap::new(),
                },
                worked: BTreeSet::new(),
            })
        } else {
            None
        };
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
                    equipment,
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
        let repair = state.timeline.events[after..]
            .iter()
            .any(|event| event.kind == "cnc_equipment_stopped");
        let equipment_changed = repair
            || state.timeline.events[after..]
                .iter()
                .any(|event| event.kind == "cnc_repair_completed");
        // Deposits take effect before manufacturing for this minute.
        let run_timed_operations = minute_only
            || !mes_state.idle_without_material
            || state.timeline.events[after..]
                .iter()
                .any(|event| event.kind == "receipt_arrival");
        if let Err(code) = super::minute_commit::project(
            tx,
            super::minute_commit::Projection {
                definition,
                settings: Some(settings),
                run,
                committed_events: after,
                clock: minute,
                receipt_inspection: settings.default_receipt_inspection(),
                timed_minute: Some(minute as i64),
                scan_retained_timeline: false,
                project_equipment: components || equipment_changed,
                run_timed_operations,
            },
            state,
        )? {
            anyhow::bail!(code);
        }
        if let Some(event) = state.timeline.events[after..]
            .iter()
            .rev()
            .find(|event| event.kind == "cnc_repair_completed")
        {
            *last_repair = event.minute;
        }
        for event in state.timeline.events[after..].iter() {
            *good_parts += committed_good_quantity(event)?;
        }
        anyhow::ensure!(
            state.timeline.events.len() as u64 <= max_segment_events,
            "SEGMENT_EVENT_BUDGET"
        );
        state.compact_host_minute();
        if components && minute < profile.end {
            let assets = state.timeline.events[after..]
                .iter()
                .filter(|event| event.kind == equipment_facts::STOPPED)
                .map(|event| {
                    event.payload["asset"]
                        .as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| anyhow::anyhow!("missing stopped asset"))
                })
                .collect::<anyhow::Result<Vec<_>>>()?;
            for asset in assets {
                state
                    .execute(
                        Command::RepairEquipment { asset },
                        &definition.event_rules,
                        model,
                    )
                    .map_err(anyhow::Error::msg)?;
                tx.execute(
                    "UPDATE scenario_runs SET cursor=cursor+1 WHERE id=?1",
                    [run],
                )?;
            }
        } else if !components && repair && minute < profile.end {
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
        if minute_only || !mes_state.idle_without_material || state.timeline.events.len() > after {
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
