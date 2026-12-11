<?php

namespace Tests\Feature\Api;

use App\Models\BatchStep;
use App\Models\Inspection;
use App\Models\InspectionPlan;
use App\Models\Material;
use App\Models\MaterialLot;
use App\Models\User;
use App\Services\Quality\InboundInspectionService;
use App\Support\InspectionPermissions;
use Database\Seeders\RolesAndPermissionsSeeder;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\DB;
use Tests\TestCase;

// Copy into the pinned OpenMES backend's tests/Feature/Api directory.
class MomBatchIsolationTest extends TestCase
{
    use RefreshDatabase;

    public function test_quarantine_and_release_affect_only_the_selected_lot(): void
    {
        $this->seed(RolesAndPermissionsSeeder::class);
        DB::table('system_settings')->updateOrInsert(
            ['key' => 'lot_tracking_enabled'], ['value' => json_encode(true)],
        );

        $inspector = User::factory()->create();
        $inspector->assignRole('Operator');
        $inspector->givePermissionTo(InspectionPermissions::PERFORM);
        $decider = User::factory()->create(['tenant_id' => $inspector->tenant_id]);
        $decider->assignRole('Operator');
        $decider->givePermissionTo(InspectionPermissions::DISPOSITION);
        $material = Material::factory()->create(['tenant_id' => $inspector->tenant_id]);
        $plan = InspectionPlan::create([
            'name' => 'Incoming check',
            'material_id' => $material->id,
            'criteria' => [['name' => 'Visual', 'type' => 'pass_fail', 'required' => true]],
            'is_active' => true,
            'published_at' => now(),
        ]);

        // Both lots use the same material and plan, but feed different work orders.
        [$targetInspection, $targetLot] = $this->receiveLot($material, $plan, $inspector, $decider, 'MOM-A');
        [, $controlLot] = $this->receiveLot($material, $plan, $inspector, $decider, 'MOM-B');
        $targetStep = BatchStep::factory()->create();
        $controlStep = BatchStep::factory()->create();
        $targetOrder = $targetStep->batch->work_order_id;
        $controlOrder = $controlStep->batch->work_order_id;
        $this->assertNotSame($targetOrder, $controlOrder);

        $disposition = "/api/v1/inspections/{$targetInspection->id}/disposition";
        $target = "/api/v1/material-lots/{$targetLot->id}";
        $control = "/api/v1/material-lots/{$controlLot->id}";
        $available = "/api/v1/material-lots?material_id={$material->id}&available_only=1";
        $targetIssue = ['batch_step_id' => $targetStep->id, 'quantity' => 2];
        $controlIssue = ['batch_step_id' => $controlStep->id, 'quantity' => 2];

        $this->actingAs($inspector, 'sanctum')->postJson($disposition, ['disposition' => 'quarantine'])->assertForbidden();
        $this->getJson($target)->assertOk()->assertJsonPath('data.status', MaterialLot::STATUS_RELEASED);
        $this->actingAs($decider, 'sanctum')->postJson($disposition, ['disposition' => 'quarantine'])
            ->assertOk()->assertJsonPath('data.disposition', Inspection::DISPOSITION_QUARANTINE);
        // The booked quantity stays in place, while availability is governed by status.
        $this->getJson($target)->assertOk()
            ->assertJsonPath('data.status', MaterialLot::STATUS_QUARANTINE)
            ->assertJsonPath('data.quantity_available', '10.0000');
        $this->getJson($available)->assertOk()->assertJsonCount(1, 'data')->assertJsonPath('data.0.id', $controlLot->id);

        $this->postJson("$target/consume", $targetIssue)->assertUnprocessable();
        $this->getJson("$target/genealogy/forward")->assertOk()->assertJsonCount(0, 'data.consumptions');
        $this->postJson("$control/consume", $controlIssue)->assertCreated();
        $this->assertIssuedToOrder($control, $controlOrder);

        $this->postJson($disposition, ['disposition' => 'accept'])->assertOk();
        $this->postJson($disposition, ['disposition' => 'accept'])->assertOk();
        $this->getJson($available)->assertOk()->assertJsonCount(2, 'data');
        $this->getJson($target)->assertOk()->assertJsonPath('data.status', MaterialLot::STATUS_RELEASED)
            ->assertJsonPath('data.quantity_available', '10.0000');
        $this->postJson("$target/consume", $targetIssue)->assertCreated();
        $this->assertIssuedToOrder($target, $targetOrder);
        $this->assertIssuedToOrder($control, $controlOrder);
    }

    /** @return array{Inspection, MaterialLot} */
    private function receiveLot(Material $material, InspectionPlan $plan, User $inspector, User $decider, string $lotNumber): array
    {
        $service = app(InboundInspectionService::class);
        $inspection = $service->start($material, $lotNumber, 10, $plan, $inspector);
        $service->recordResult($inspection->results->first(), ['value_boolean' => true]);
        $path = "/api/v1/inspections/{$inspection->id}";
        $this->actingAs($inspector, 'sanctum')->postJson("$path/complete")->assertOk();
        $this->actingAs($decider, 'sanctum')->postJson("$path/disposition", ['disposition' => 'accept'])->assertOk();

        return [$inspection, MaterialLot::where('inspection_id', $inspection->id)->sole()];
    }

    private function assertIssuedToOrder(string $lotPath, int $orderId): void
    {
        $this->getJson($lotPath)->assertOk()->assertJsonPath('data.quantity_available', '8.0000');
        $this->getJson("$lotPath/genealogy/forward")->assertOk()->assertJsonCount(1, 'data.consumptions')
            ->assertJsonPath('data.consumptions.0.batch_step.batch.work_order_id', $orderId);
    }
}
