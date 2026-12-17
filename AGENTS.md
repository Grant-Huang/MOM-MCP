# MOM-MCP delivery

Use the feature map and the acceptance checklist for each delivery milestone. Run the milestone gate and earlier regressions before publishing the stage. Once the tests pass, commit the stage on its own branch, push it, and open a pull request with the scope, test command, results, and any external prerequisites. Use the preceding stage branch as the base while that stage is under review. Use master once the preceding stage has merged. Keep changes to master behind pull requests.

After every milestone, report overall progress, the current stage and its acceptance/PR status, and the remaining stages.

For every delivery, update `README.md` and the relevant design documents in the same change. Record the user-visible result, affected contracts or defaults, and what was verified.

Implement all MES behavior with mocks. Public MCP metadata, schemas, calls and errors use manufacturing business terminology only. Keep mock provenance, fixtures, random seeds, model details and evaluation data behind the trusted control boundary. Verify both public discovery and direct calls.

See [DEV_STANDARD.md](DEV_STANDARD.md) for the project development, verification, and review workflow.

For MES integration use world-adapter --binding with one deployment-owned mes entry. Verify discovery and direct calls with python3 -B scripts/check_world_adapter.py. Never substitute a local run for an unavailable source.

Use scripts/start_mom_mcp.py for paired publication. The workbench only reports its listener receipt. Never infer deployment authority from the selected experiment or snapshot.

Verify external preheat evidence with python3 -B scripts/check_preheat_evidence.py. Keep source readback, DES calculations, scenario assumptions and unknown metrics distinct.

Use the role and deployment matrix in docs/DESIGN.md for UI and authorization changes. Keep simulated role selection local to the static prototype.

Use the loopback simulation laboratory at /lab for grouped W-A experiments. Run scripts/check-simulation-lab.mjs and scripts/check-preheat-receipt.py for changes to the lab lifecycle, frozen settings, or preheat receipts. Keep published site versions and the deployed MCP publication independent of experiment inputs and archive state.
