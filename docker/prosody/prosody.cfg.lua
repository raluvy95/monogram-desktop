-- Local XMPP tests only. The temporary CA and fictional accounts live in the container.

daemonize = false

modules_enabled = {
	"tls";
	"roster"; "saslauth"; "disco"; "carbons"; "pep"; "private"; "blocklist"; "vcard4"; "vcard_legacy";
	"version"; "uptime"; "time"; "ping"; "mam"; "smacks"; "csi_simple";
	-- messages kept for an account that is offline, delivered (with a <delay> stamp) when it logs in
	"offline";
}

modules_disabled = { "s2s"; "dialback" }
c2s_require_encryption = true
ssl = { key = "/tmp/xmpp/localhost.key"; certificate = "/tmp/xmpp/localhost.crt" }
allow_registration = false

c2s_ports = { 5222 }
s2s_ports = {}
http_ports = {}
https_ports = {}

log = { { levels = { min = "info" }, to = "console" } }

VirtualHost "localhost"
	authentication = "internal_hashed"
	default_archive_policy = true
	archive_expires_after = "1d"

Component "muc.localhost" "muc"
	modules_enabled = { "muc_mam" }
	muc_log_all_rooms = true
	-- Only explicit archive queries should recover missed room messages.
	max_history_messages = 0
	restrict_room_creation = false
	-- A new room is usable at once. By default it stays locked until its creator submits a configuration.
	muc_room_locking = false
