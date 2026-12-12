<?php
// Use only a disposable, migrated OpenMES SQLite database.
require 'vendor/autoload.php';
$app = require 'bootstrap/app.php';
$app->make(Illuminate\Contracts\Console\Kernel::class)->bootstrap();
if (! app()->environment('testing') || config('database.default') !== 'sqlite') {
    throw new RuntimeException('Use a disposable OpenMES test database');
}
$app->make(Database\Seeders\RolesAndPermissionsSeeder::class)->run();
$actor = App\Models\User::factory()->create();
$actor->assignRole('Operator');
$tenant = ['tenant_id' => $actor->tenant_id];
$line = App\Models\Line::factory()->create($tenant);
$actor->lines()->attach($line->id);
$order = App\Models\WorkOrder::factory()->done()->create($tenant + [
    'line_id' => $line->id, 'due_date' => '2026-05-15 12:00:00',
    'completed_at' => '2026-05-15 12:30:00',
]);
$batch = App\Models\Batch::factory()->create(['work_order_id' => $order->id]);
$check = App\Models\QualityCheck::factory()->create($tenant + [
    'batch_id' => $batch->id, 'checked_by' => $actor->id, 'checked_at' => '2026-05-15 12:15:00',
    'production_quantity' => 10, 'all_passed' => false,
]);
$station = App\Models\Workstation::factory()->create(['line_id' => $line->id]);
$reason = App\Models\DowntimeReason::factory()->unplanned()->create($tenant + ['code' => 'SPINDLE-TEST']);
App\Models\ProductionDowntime::factory()->create($tenant + [
    'line_id' => $line->id, 'workstation_id' => $station->id, 'downtime_reason_id' => $reason->id,
    'started_at' => '2026-05-14 23:50:00', 'ended_at' => '2026-05-15 00:20:00',
    'duration_minutes' => 30,
]);
$warehouse = App\Models\Warehouse::factory()->create($tenant);
$lot = App\Models\MaterialLot::factory()->quarantine()->create($tenant + [
    'warehouse_id' => $warehouse->id, 'quantity_received' => 12, 'quantity_available' => 12,
]);
echo json_encode([
    'lineId' => $line->id, 'orderId' => $order->id, 'batchId' => $batch->id,
    'checkId' => $check->id, 'workstationId' => $station->id, 'lotId' => $lot->id,
    'materialId' => $lot->material_id, 'warehouseId' => $warehouse->id,
    'token' => $actor->createToken('native-analysis-fixture')->plainTextToken,
], JSON_THROW_ON_ERROR);
