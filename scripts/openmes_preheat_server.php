<?php

// A minute is applied inside the native OpenMES application and committed with its receipt.
declare(strict_types=1);

use App\Models\{Batch, BatchStep, BatchStepLotConsumption, DowntimeReason, Line, Material, MaterialLot,
    ProductionDowntime, ProductType, Tenant, User, Warehouse, WorkOrder, Workstation};
use App\Services\Production\DowntimeService;
use App\Services\WorkOrder\BatchService;
use App\Support\TenantContext;
use Illuminate\Contracts\Console\Kernel;
use Illuminate\Database\Schema\Blueprint;
use Illuminate\Support\Facades\{DB, Hash, Schema};
use Illuminate\Support\Carbon;

function requirePreheat(bool $condition, string $message): void
{
    if (! $condition) {
        throw new RuntimeException($message);
    }
}

$backend = realpath((string) getenv('MOM_OPENMES_PREHEAT_BACKEND'));
requirePreheat($backend !== false && is_file($backend.'/vendor/autoload.php'), 'Missing OpenMES backend');
chdir($backend);
require $backend.'/vendor/autoload.php';
$app = require $backend.'/bootstrap/app.php';
$app->make(Kernel::class)->bootstrap();
$database = realpath((string) getenv('DB_DATABASE'));
requirePreheat($app->environment('testing') && config('database.default') === 'sqlite'
    && $database !== false && $database === realpath(config('database.connections.sqlite.database')),
    'OpenMES requires a dedicated testing SQLite database');

if (($argv[1] ?? '') === '--register-empty-simulation') {
    requirePreheat(DB::table('work_orders')->doesntExist() && DB::table('lines')->doesntExist()
        && ! Schema::hasTable('mom_preheat_receipts'), 'Register a fresh OpenMES test database only');
    Schema::create('mom_preheat_receipts', function (Blueprint $table): void {
        $table->string('job', 32);
        $table->unsignedInteger('minute');
        $table->string('digest', 64);
        $table->text('receipt');
        $table->text('state');
        $table->primary(['job', 'minute']);
    });
    exit(0);
}
requirePreheat(Schema::hasTable('mom_preheat_receipts'), 'OpenMES simulation registration missing');

function prepareOpenMes(string $job): array
{
    $code = strtoupper(substr($job, 0, 12));
    $isolated = Tenant::create(['name' => 'W-A 模拟 '.$code]);
    $tenant = ['tenant_id' => $isolated->id];
    app(TenantContext::class)->set($isolated->id);
    $actor = User::factory()->create($tenant + [
        'name' => 'W-A 仿真操作员', 'password' => Hash::make(bin2hex(random_bytes(32))),
    ]);
    $actor->assignRole('Operator');
    $line = Line::factory()->create($tenant + ['code' => 'WA-'.$code, 'name' => 'W-A 泵壳加工']);
    $actor->lines()->attach($line->id);
    $station = Workstation::factory()->create([
        'line_id' => $line->id, 'code' => 'WA-VMC-'.$code, 'name' => '数控加工中心 VMC-01',
    ]);
    $product = ProductType::factory()->create($tenant + [
        'code' => 'WA-PUMP-'.$code, 'name' => 'CNC 泵壳成品',
        'description' => '铝合金泵壳机加工后通过成品检验', 'unit_of_measure' => 'pcs',
    ]);
    $material = Material::factory()->create($tenant + [
        'code' => 'WA-BLANK-'.$code, 'name' => 'CNC 泵壳毛坯',
        'description' => '用于 CNC 泵壳机加工的铝合金毛坯', 'unit_of_measure' => 'pcs',
    ]);
    $warehouse = Warehouse::factory()->create($tenant + [
        'code' => 'WA-RAW-'.$code, 'name' => 'W-A 机加工原料仓',
    ]);
    $lot = MaterialLot::factory()->create($tenant + [
        'material_id' => $material->id, 'lot_number' => 'WA-BLANK-'.$code,
        'warehouse_id' => $warehouse->id,
        'quantity_received' => 10, 'quantity_available' => 10,
    ]);
    $reason = DowntimeReason::factory()->unplanned()->create($tenant + [
        'code' => 'WA-STOP-'.$code, 'name' => '立式加工中心故障',
    ]);
    return [
        'tenant' => $actor->tenant_id, 'actor' => $actor->id, 'line' => $line->id,
        'station' => $station->id, 'product' => $product->id, 'lot' => $lot->id,
        'reason' => $reason->id, 'order' => null, 'batch' => null, 'step' => null, 'stop' => null,
    ];
}

function minuteInOpenMes(array $message, array $state): array
{
    app(TenantContext::class)->set($state['tenant']);
    $actor = User::findOrFail($state['actor']);
    $downtime = app(DowntimeService::class);
    $process = app(BatchService::class);
    foreach ($message['events'] as $event) {
        switch ($event['kind']) {
            case 'work_order_arrival':
                requirePreheat($state['order'] === null, 'Single-order preheat received an extra order');
                $order = WorkOrder::create([
                    'tenant_id' => $state['tenant'], 'line_id' => $state['line'],
                    'product_type_id' => $state['product'], 'order_no' => 'WA-PUMP-'.strtoupper(substr($message['job'], 0, 12)),
                    'description' => '铝合金泵壳小批试制', 'planned_qty' => 10, 'produced_qty' => 0,
                    'process_snapshot' => [], 'status' => WorkOrder::STATUS_ACCEPTED, 'priority' => 0,
                ]);
                $batch = Batch::create(['work_order_id' => $order->id, 'batch_number' => 1,
                    'target_qty' => 10, 'produced_qty' => 0, 'status' => Batch::STATUS_PENDING]);
                $step = BatchStep::factory()->create(['batch_id' => $batch->id,
                    'name' => '泵壳加工与检验', 'step_number' => 1, 'workstation_id' => $state['station']]);
                $state['order'] = $order->id;
                $state['batch'] = $batch->id;
                $state['step'] = $step->id;
                break;
            case 'cnc_equipment_stopped':
                requirePreheat($state['stop'] === null, 'Overlapping OpenMES equipment stop');
                $state['stop'] = $downtime->start(Line::findOrFail($state['line']), $state['reason'], $actor,
                    $state['station'], 'DES simulation minute '.$message['minute'])->id;
                break;
            case 'cnc_repair_completed':
                $downtime->stop(ProductionDowntime::findOrFail($state['stop']));
                $state['stop'] = null;
                break;
            case 'inspection_operations_completed':
                $completion = $event['payload']['completions'][0];
                requirePreheat($completion['result'] === 'pass' && $state['stop'] === null,
                    'Finish requires passing inspection and an available workstation');
                $process->completeStep(BatchStep::findOrFail($state['step']), $actor);
                break;
        }
    }
    if ($message['consumed'] > 0) {
        requirePreheat($state['stop'] === null && $message['consumed'] === 10, 'Invalid OpenMES material issue');
        $lot = MaterialLot::findOrFail($state['lot']);
        $lot->consume((float) $message['consumed']);
        BatchStepLotConsumption::create([
            'batch_step_id' => $state['step'], 'material_lot_id' => $lot->id,
            'quantity_consumed' => $message['consumed'], 'consumed_at' => now(), 'recorded_by_id' => $actor->id,
        ]);
    }
    if ($message['start']) {
        requirePreheat($state['stop'] === null, 'Cannot start an OpenMES operation during a stop');
        $process->startStep(BatchStep::findOrFail($state['step']), $actor);
    }
    return $state;
}

function observeOpenMes(array $state): array
{
    app(TenantContext::class)->set($state['tenant']);
    $order = WorkOrder::find($state['order']);
    $stops = ProductionDowntime::where('line_id', $state['line'])->where('downtime_reason_id', $state['reason']);
    $closed = (clone $stops)->whereNotNull('ended_at')->count();
    $done = Batch::whereKey($state['batch'])->where('status', Batch::STATUS_DONE)->count();
    return [
        'orders' => (int) ($order !== null), 'order_state' => $order?->status,
        'raw' => (float) MaterialLot::findOrFail($state['lot'])->quantity_available,
        'finished' => (float) ($order?->produced_qty ?? 0), 'completed_batches' => $done,
        'stop_open' => $stops->count() > $closed, 'stops' => $stops->count(), 'repairs' => $closed,
    ];
}

function preheatReply(array $message): void
{
    echo 'MOM='.json_encode($message, JSON_THROW_ON_ERROR).PHP_EOL;
    flush();
}

$fileIdentity = stat($database);
requirePreheat($fileIdentity !== false, 'OpenMES simulation identity unavailable');
preheatReply(['ready' => true, 'identity' => [$database, $fileIdentity['dev'], $fileIdentity['ino']]]);
while (($line = fgets(STDIN)) !== false) {
    $message = json_decode($line, true, flags: JSON_THROW_ON_ERROR);
    $job = $message['job'];
    $minute = $message['minute'];
    requirePreheat(preg_match('/^[0-9a-f]{32}$/D', $job) === 1 && is_int($minute) && $minute >= 0
        && $minute <= 7 * 1440, 'Invalid OpenMES preheat minute');
    $digest = hash('sha256', json_encode($message, JSON_THROW_ON_ERROR));
    $replayed = DB::transaction(function () use ($message, $job, $minute, $digest): bool {
        $scope = DB::table('mom_preheat_receipts')->where('job', $job);
        $old = (clone $scope)->where('minute', $minute)->first();
        if ($old) {
            requirePreheat($old->digest === $digest, 'Conflicting replay for a committed OpenMES minute');
            return true;
        }
        $last = $scope->orderByDesc('minute')->first();
        requirePreheat($minute === ($last ? $last->minute + 1 : 0), 'Noncontiguous OpenMES preheat minute');
        // Only this worker process uses the virtual clock; the web app keeps its real clock.
        Carbon::setTestNow(Carbon::parse('2030-01-01T14:00:00Z')->addMinutes($minute));
        $state = $last ? minuteInOpenMes($message, json_decode($last->state, true)) : prepareOpenMes($job);
        $observed = observeOpenMes($state);
        requirePreheat($observed['raw'] == $message['raw']
            && $observed['finished'] == $message['finished'], 'OpenMES quantities do not match this minute');
        DB::table('mom_preheat_receipts')->insert([
            'job' => $job, 'minute' => $minute, 'digest' => $digest,
            'receipt' => json_encode($observed, JSON_THROW_ON_ERROR),
            'state' => json_encode($state, JSON_THROW_ON_ERROR),
        ]);
        return false;
    });
    preheatReply(['written' => $minute]);
    $scope = DB::table('mom_preheat_receipts')->where('job', $job);
    $saved = (clone $scope)->where('minute', $minute)->firstOrFail();
    $observed = json_decode($saved->receipt, true, flags: JSON_THROW_ON_ERROR);
    if ((int) $scope->max('minute') === $minute) {
        requirePreheat(observeOpenMes(json_decode($saved->state, true)) == $observed,
            'Committed OpenMES records do not match the receipt');
    }
    // The reply for either path comes from the committed receipt.
    preheatReply(['minute' => $minute, 'observed' => $observed, 'replayed' => $replayed]);
}
