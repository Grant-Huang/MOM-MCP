<?php

namespace Tests\Feature\Api;

use App\Models\DowntimeReason;
use App\Models\Line;
use App\Models\OeeRecord;
use App\Models\ProductionDowntime;
use App\Models\User;
use App\Models\Workstation;
use Database\Seeders\RolesAndPermissionsSeeder;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Auth;
use Tests\TestCase;

// Characterize the pinned source using two synthetic lines in the same tenant.
class MomAnalysisScopeTest extends TestCase
{
    use RefreshDatabase;

    public function test_oee_and_downtime_are_not_scoped_like_work_orders(): void
    {
        $this->seed(RolesAndPermissionsSeeder::class);
        $actor = User::factory()->create();
        $actor->assignRole('Operator');
        $line = Line::factory()->create(['tenant_id' => $actor->tenant_id]);
        $otherLine = Line::factory()->create(['tenant_id' => $actor->tenant_id]);
        $actor->lines()->attach($line->id);
        $this->assertFalse($actor->lines()->whereKey($otherLine->id)->exists());
        foreach ([$line, $otherLine] as $fixtureLine) {
            $attributes = ['tenant_id' => $actor->tenant_id, 'line_id' => $fixtureLine->id];
            OeeRecord::factory()->create($attributes + ['record_date' => '2026-05-15']);
            ProductionDowntime::factory()->create($attributes);
        }

        $this->getJson('/api/v1/oee')->assertUnauthorized();
        Auth::forgetGuards();
        $this->getJson('/api/v1/downtimes')->assertUnauthorized();
        Auth::forgetGuards();
        $token = $actor->createToken('analysis-scope-fixture')->plainTextToken;
        $this->withToken($token);
        foreach (['oee', 'downtimes'] as $endpoint) {
            // The filter selects a row but is not a source authorization check.
            foreach ([$line, $otherLine] as $fixtureLine) {
                Auth::forgetGuards();
                $this->getJson("/api/v1/$endpoint?line_id={$fixtureLine->id}&page=1&per_page=10")
                    ->assertOk()->assertJsonCount(1, 'data')->assertJsonPath('data.0.line_id', $fixtureLine->id);
            }
        }

        // Only the line provisioned in this fixture is projected into the snapshot.
        // Use a fixed calendar day so the OEE inputs have a common time window.
        Auth::forgetGuards();
        $row = $this->getJson("/api/v1/oee?line_id={$line->id}&page=1&per_page=10")
            ->assertOk()->assertJsonCount(1, 'data')->assertJsonPath('data.0.line_id', $line->id)
            ->json('data.0');
        $day = substr($row['record_date'], 0, 10);
        $from = new \DateTimeImmutable("{$day}T00:00:00+00:00");
        $maintenance = $this->readEquipmentFailures($line, $from);
        fwrite(STDOUT, 'MOM_ANALYSIS_SNAPSHOT=' . json_encode([
            'source' => 'openmes-test',
            'site' => 'LINE-TEST',
            'observed_at' => gmdate(DATE_ATOM),
            'material' => (object) [],
            'lots' => (object) [],
            'equipment' => ['LINE-DAY' => [
                'resource' => $line->code,
                'scope' => 'line',
                'from' => $from->format(DATE_ATOM),
                'until' => $from->modify('+1 day')->format(DATE_ATOM),
                'planned_seconds' => $this->wholeAmount($row['planned_minutes'] ?? null, 60),
                'running_seconds' => $this->wholeAmount($row['operating_minutes'] ?? null, 60),
                'ideal_seconds_per_piece' => $this->wholeAmount($row['ideal_cycle_minutes'] ?? null, 60),
                'total_pieces' => $this->wholeAmount($row['total_produced'] ?? null),
                'good_pieces' => $this->wholeAmount($row['good_produced'] ?? null),
            ]],
            'maintenance' => ['EQUIPMENT-DAY' => $maintenance],
        ], JSON_THROW_ON_ERROR) . PHP_EOL);
    }

    private function readEquipmentFailures(Line $line, \DateTimeImmutable $from): array
    {
        $equipment = Workstation::factory()->create(['line_id' => $line->id]);
        $fault = DowntimeReason::factory()->unplanned()->create(['code' => 'fixture-spindle-fault']);
        $planned = DowntimeReason::factory()->planned()->create(['code' => 'fixture-planned-maintenance']);
        $scope = ['line_id' => $line->id, 'workstation_id' => $equipment->id, 'tenant_id' => $line->tenant_id];
        $stopped = $from->modify('+8 hours');
        $failure = ProductionDowntime::factory()->create($scope + [
            'downtime_reason_id' => $fault->id,
            'started_at' => $stopped,
            'ended_at' => $stopped->modify('+30 minutes'),
            'duration_minutes' => 30,
        ]);
        ProductionDowntime::factory()->create($scope + [
            'downtime_reason_id' => $planned->id,
            'started_at' => $stopped->modify('+2 hours'),
            'ended_at' => $stopped->modify('+2 hours 15 minutes'),
            'duration_minutes' => 15,
        ]);

        Auth::forgetGuards();
        $rows = $this->getJson("/api/v1/downtimes?line_id={$line->id}&workstation_id={$equipment->id}&page=1&per_page=10")
            ->assertOk()->assertJsonCount(2, 'data')->json('data');
        // Recognize the configured failure code; other unplanned reasons do not imply a fault.
        $repairs = [];
        foreach ($rows as $row) {
            $this->assertSame($line->id, $row['line_id']);
            $this->assertSame($equipment->id, $row['workstation_id']);
            if ($row['reason']['code'] === $fault->code) {
                $repairs[] = [
                    'failure_ref' => 'STOP-'.$row['id'],
                    'reason' => $row['reason']['code'],
                    'stopped_at' => $row['started_at'],
                    'restored_at' => $row['ended_at'],
                ];
            }
        }
        $this->assertCount(1, $repairs);
        $this->assertSame('STOP-'.$failure->id, $repairs[0]['failure_ref']);

        return [
            'equipment' => $equipment->code,
            'from' => $from->format(DATE_ATOM),
            'until' => $from->modify('+1 day')->format(DATE_ATOM),
            'operating_seconds' => null, // The fixture's OEE runtime belongs to the whole line.
            'failures' => $repairs,
        ];
    }

    private function wholeAmount(mixed $value, int $scale = 1): ?int
    {
        if (! is_numeric($value)) {
            return null;
        }
        $amount = (float) $value * $scale;
        $whole = round($amount);

        // The candidate supports whole seconds and pieces. Keep unsupported precision unknown.
        return $whole >= 0 && $whole < PHP_INT_MAX && abs($whole - $amount) < 1e-9 ? (int) $whole : null;
    }
}
