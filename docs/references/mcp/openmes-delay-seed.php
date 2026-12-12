<?php
// Seed only the disposable OpenMES SQLite acceptance service.
require 'vendor/autoload.php';
$app = require 'bootstrap/app.php';
$app->make(Illuminate\Contracts\Console\Kernel::class)->bootstrap();
if (! app()->environment('testing') || config('database.default') !== 'sqlite') {
    throw new RuntimeException('Use a disposable OpenMES test database');
}
$app->make(Database\Seeders\RolesAndPermissionsSeeder::class)->run();
$employee = App\Models\User::factory()->create();
$tenant = ['tenant_id' => $employee->tenant_id];
$other = App\Models\User::factory()->create($tenant);
$bindings = [];
foreach ([$employee, $other] as $index => $operator) {
    $operator->assignRole('Operator');
    $line = App\Models\Line::factory()->create($tenant);
    $operator->lines()->attach($line->id);
    $orders = [];
    foreach ($index === 0 ? ['WO-123', 'WO-124'] : ['WO-999'] as $number) {
        $order = App\Models\WorkOrder::factory()->done()->create($tenant + [
            'order_no' => $number, 'line_id' => $line->id,
            'due_date' => '2026-05-15 12:00:00', 'completed_at' => '2026-05-15 12:30:00',
        ]);
        if ($number !== 'WO-124') {
            App\Models\WorkOrderStop::factory()->create($tenant + [
                'work_order_id' => $order->id, 'stopped_by_id' => $operator->id,
                'type' => App\Enums\WorkOrderStopType::MaterialShortage,
                'reason' => 'Non-public fixture note',
                'stopped_at' => '2026-05-15 11:25:00', 'resumed_at' => '2026-05-15 12:10:00',
                'resumed_by_id' => $operator->id,
            ]);
        }
        $orders[] = ['orderId' => $order->id, 'workOrder' => $number, 'lineId' => $line->id,
            'reference' => 'ORDER-' . substr($number, 3), 'line' => $index === 0 ? 'LINE-A' : 'LINE-B'];
    }
    $bindings[] = ['token' => $operator->createToken('delay-analysis-fixture')->plainTextToken, 'orders' => $orders];
}
echo json_encode($bindings, JSON_THROW_ON_ERROR);
