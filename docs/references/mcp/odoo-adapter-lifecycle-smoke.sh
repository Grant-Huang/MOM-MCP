#!/usr/bin/env bash
# Run from the MOM-MCP root with an isolated local Docker daemon.
set -euo pipefail
umask 077
case "${1:-}" in
  '') module=mrp ;;
  --sales-relation) module=sale_mrp ;;
  *) echo 'Usage: odoo-adapter-lifecycle-smoke.sh [--sales-relation]' >&2; exit 2 ;;
esac
if [ "$#" -gt 1 ]; then
  echo 'Usage: odoo-adapter-lifecycle-smoke.sh [--sales-relation]' >&2
  exit 2
fi
name=mom-odoo-lifecycle-$$
db=$name-db
network=$name-network
sandbox=$(mktemp -d)
sample=$sandbox/sample.json
cleanup() {
  docker rm -f -v "$name" "$db" >/dev/null 2>&1 || true
  docker network rm "$network" >/dev/null 2>&1 || true
  rm -rf "$sandbox"
}
trap cleanup EXIT
image=${MOM_ODOO_TEST_IMAGE:-odoo@sha256:03a47921f9eef2c225ded1167fe7828465d2b3177883f30d173bb1c3c792949b}
export MOM_ODOO_ADAPTER_SMOKE="${MOM_ODOO_ADAPTER_SMOKE:-target/debug/examples/external_order_smoke}"
if [ "$module" = mrp ] && [ ! -x "$MOM_ODOO_ADAPTER_SMOKE" ]; then
  echo 'Build external_order_smoke or set MOM_ODOO_ADAPTER_SMOKE' >&2
  exit 1
fi
docker network create "$network" >/dev/null
docker run -d --name "$db" --network "$network" -e POSTGRES_USER=odoo -e POSTGRES_PASSWORD=odoo postgres:16 >/dev/null
for attempt in $(seq 1 30); do
  if docker exec "$db" pg_isready -h 127.0.0.1 -U odoo >/dev/null 2>&1; then break; fi
  sleep 1
done
docker run -d --name "$name" --network "$network" -e HOST="$db" -e USER=odoo -e PASSWORD=odoo -p 127.0.0.1::8069 "$image" -d m3_sample -i "$module" --without-demo=all >/dev/null
address=$(docker port "$name" 8069/tcp)
for attempt in $(seq 1 180); do
  if docker logs "$name" 2>&1 | grep 'Registry loaded' >/dev/null; then break; fi
  sleep 1
done
docker logs "$name" 2>&1 | grep 'Registry loaded' >/dev/null
seed_odoo() {
  docker exec -i "$name" odoo shell -d m3_sample --db_host="$db" --db_user=odoo --db_password=odoo --no-http 2>"$sandbox/seed.log" |
    sed -n 's/^M3_SAMPLE=//p' > "$sample"
}

if [ "$module" = sale_mrp ]; then
  seed_odoo < docs/references/mcp/odoo-sales-relation-fixture.py
  MOM_ODOO_RELATION_ORIGIN="http://$address" MOM_ODOO_RELATION_FIXTURE="$sample" \
    cargo test --locked --test odoo_relation reads_live_odoo_relations_with_two_company_identities -- --ignored --exact
  exit
fi

seed_odoo <<'PY'
from datetime import datetime, timedelta
import json
a = env.company
b = env['res.company'].create({'name': 'M3 Other Company'})
def record(company):
    scoped = env(context=dict(env.context, allowed_company_ids=[company.id]))
    if not scoped['stock.warehouse'].search_count([('company_id', '=', company.id)]):
        scoped['stock.warehouse'].create({'company_id': company.id, 'name': 'M3 Warehouse', 'code': 'M3WH'})
    product = scoped['product.product'].create({'name': 'M3 sample', 'is_storable': True, 'company_id': company.id})
    return scoped['mrp.production'].create({'product_id': product.id, 'product_qty': 1, 'company_id': company.id})
visible, hidden = record(a), record(b)
expected_utc = '2026-11-01 08:30:00'
def token(company, login):
    actor = env['res.users'].with_context(no_reset_password=True).create({
        'name': login, 'login': login, 'company_id': company.id,
        'company_ids': [(6,0,[company.id])],
        'group_ids': [(6,0,[env.ref('base.group_user').id, env.ref('mrp.group_mrp_user').id])]
    })
    return env['res.users.apikeys'].with_user(actor).sudo()._generate(
        'rpc', 'M3 acceptance', datetime.now() + timedelta(hours=1))
key = token(a, 'm3-primary')
witness = token(b, 'm3-witness')
env.flush_all()
env.cr.execute('UPDATE mrp_production SET write_date = %s WHERE id = %s', (expected_utc, visible.id))
env.cr.commit()
print('M3_SAMPLE=' + json.dumps({'database':'m3_sample','token':key,'witness':witness,'visible':visible.id,'hidden':hidden.id,'expected_utc':expected_utc}))
PY

python3 - "$sample" "$address" "$name" "$db" <<'PY'
import json, os, subprocess, sys
from urllib.error import HTTPError
from urllib.request import Request, urlopen
with open(sys.argv[1]) as f:
    sample = json.load(f)
cmd = [os.environ['MOM_ODOO_ADAPTER_SMOKE'], 'odoo', 'http://' + sys.argv[2],
       str(sample['visible']), str(sample['hidden']), 'draft']
env = dict(os.environ, MOM_ODOO_DATABASE=sample['database'], MOM_SAMPLE_TOKEN=sample['token'],
           MOM_ODOO_WITNESS_TOKEN=sample['witness'])
endpoint = 'http://' + sys.argv[2] + '/json/2/mrp.production/search_read'

def read_source_time(record_id, token, context):
    body = json.dumps({
        'domain': [['id', '=', record_id]],
        'fields': ['id', 'write_date'],
        'limit': 2,
        'context': context,
    }).encode()
    request = Request(endpoint, data=body, headers={
        'Authorization': 'Bearer ' + token,
        'X-Odoo-Database': sample['database'],
        'Content-Type': 'application/json',
    })
    with urlopen(request, timeout=8) as response:
        row, = json.load(response)
    assert row['id'] == record_id
    return row['write_date']

def check_adapter(command, credentials, source_time, *, require_witness=True):
    utc = source_time.replace(' ', 'T') + 'Z'
    if require_witness:
        command = [*command, '--require-odoo-witness']
    subprocess.run(command, env=dict(credentials, MOM_SAMPLE_SOURCE_UPDATED_AT=utc), check=True)

before = sample['expected_utc']
for context in ({}, {'tz': 'America/Vancouver'}, {'tz': 'Asia/Tokyo'}):
    assert read_source_time(sample['visible'], sample['token'], context) == before, context
check_adapter(cmd, env, before)
print("Odoo write_date: UTC storage matches all three JSON-2 timezone contexts")
confirm = f"""
order = env['mrp.production'].browse({int(sample['visible'])})
assert order.state == 'draft'
order.action_confirm()
assert order.state == 'confirmed'
env.cr.commit()
"""
def run_odoo_shell(script):
    subprocess.run(
        ['docker', 'exec', '-i', sys.argv[3], 'odoo', 'shell', '-d', sample['database'],
         '--db_host=' + sys.argv[4], '--db_user=odoo', '--db_password=odoo', '--no-http'],
        input=script, text=True, check=True, stdout=subprocess.DEVNULL,
    )

run_odoo_shell(confirm)
cmd[-1] = 'confirmed'
after = read_source_time(sample['visible'], sample['token'], {})
assert after > before, 'Odoo source update time did not advance after confirmation'
check_adapter(cmd, env, after)
cmd[-1] = 'draft'
cmd[3:5] = reversed(cmd[3:5])
env['MOM_SAMPLE_TOKEN'], env['MOM_ODOO_WITNESS_TOKEN'] = env['MOM_ODOO_WITNESS_TOKEN'], env['MOM_SAMPLE_TOKEN']
witness_time = read_source_time(sample['hidden'], sample['witness'], {})
check_adapter(cmd, env, witness_time)
run_odoo_shell("""
key = env['res.users.apikeys'].sudo().search([
    ('user_id.login', '=', 'm3-primary'), ('name', '=', 'M3 acceptance')
])
assert len(key) == 1
key.unlink()
env.cr.commit()
""")
try:
    read_source_time(sample['visible'], sample['token'], {})
except HTTPError as error:
    assert error.code == 401, f'Expected Odoo HTTP 401 after revocation, received {error.code}'
else:
    raise AssertionError('Revoked API key still reads its former work order')

revoked = subprocess.run(
    [*cmd[:3], str(sample['visible']), str(sample['hidden']), 'confirmed', '--require-odoo-witness'],
    env=dict(env, MOM_SAMPLE_TOKEN=sample['token'], MOM_ODOO_WITNESS_TOKEN=sample['witness']),
    text=True, capture_output=True,
)
assert (revoked.returncode, revoked.stdout, revoked.stderr.strip()) == (
    1, '', 'Visible record: source unavailable',
), 'Adapter did not return the expected sanitized source error'
# After revocation, the surviving identity's read is a liveness check.
del env['MOM_ODOO_WITNESS_TOKEN']
check_adapter(cmd, env, witness_time, require_witness=False)
print("Odoo revocation: HTTP 401, sanitized Adapter error, independent reader unaffected")
print("Odoo source time: Adapter matched all three JSON-2 source observations")
print("Odoo lifecycle: draft -> confirmed verified through the read-only adapter")
PY
