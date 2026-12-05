#!/usr/bin/env bash
set -euo pipefail
config=/run/sw06/odoo.conf

configure() {
    install -d -m 0700 -o odoo -g odoo /run/sw06
    install -m 0400 -o odoo -g odoo /run/local-secrets/odoo-admin /run/sw06/odoo-admin
    umask 077
    cat > "$config" <<CONFIG
[options]
addons_path = /usr/lib/python3/dist-packages/odoo/addons
data_dir = /var/lib/odoo
db_host = postgres
db_port = 5432
db_user = sw06_app
db_password = $(cat /run/local-secrets/odoo-db)
db_name = $SW06_DATABASE
dbfilter = ^$SW06_DATABASE$
list_db = False
proxy_mode = False
admin_passwd = $(cat /run/local-secrets/odoo-master)
CONFIG
    chown odoo:odoo "$config"
}

check_instance() {
    SW06_CHECK="$1" runuser -u odoo -- odoo shell -c "$config" --no-http <<'PY'
import os
from pathlib import Path

parameters = env["ir.config_parameter"].sudo()
instance = "sw06:simulated:" + env.cr.dbname
current = parameters.get_param("mom_sw06.instance")
if not current and os.environ["SW06_CHECK"] == "init":
    admin_password = Path("/run/sw06/odoo-admin").read_text().strip()
    env.ref("base.user_admin").write({"password": admin_password})
    parameters.set_param("mom_sw06.instance", instance)
    env.cr.commit()
    current = instance
if current != instance:
    raise RuntimeError("Odoo simulation identity mismatch")
env.cr.execute("SELECT rolsuper, rolcreatedb, rolcreaterole FROM pg_roles WHERE rolname = current_user")
if env.cr.fetchone() != (False, False, False):
    raise RuntimeError("Odoo simulation database role has elevated privileges")
print(current)
PY
}

case "${1:-}" in
    init)
        configure
        runuser -u odoo -- odoo -c "$config" -i mrp --without-demo=all --stop-after-init --no-http
        check_instance init
        ;;
    verify)
        check_instance verify
        ;;
    serve)
        configure
        exec runuser -u odoo -- odoo -c "$config"
        ;;
    *) exit 2 ;;
esac
