CREATE TABLE IF NOT EXISTS sessions (
    token_hash text PRIMARY KEY,
    expires timestamptz NOT NULL
);
CREATE TABLE IF NOT EXISTS login_attempts (
    attempted_at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE IF NOT EXISTS runs (
    id text PRIMARY KEY,
    status text NOT NULL,
    provider text NOT NULL,
    model text NOT NULL,
    prompt text NOT NULL,
    task jsonb,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS runs_status_created ON runs(status, created_at);
CREATE TABLE IF NOT EXISTS events (
    id bigserial PRIMARY KEY,
    run_id text NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
    kind text NOT NULL,
    body text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS events_run_id ON events(run_id, id);
CREATE TABLE IF NOT EXISTS provider_settings (
    id text PRIMARY KEY,
    base text NOT NULL,
    encrypted_key text
);
ALTER TABLE provider_settings ADD COLUMN IF NOT EXISTS wire_api text NOT NULL DEFAULT 'auto';
CREATE TABLE IF NOT EXISTS preferences (
    singleton boolean PRIMARY KEY CHECK (singleton),
    provider text NOT NULL,
    model text NOT NULL,
    worker_provider text NOT NULL DEFAULT '',
    worker_model text NOT NULL DEFAULT ''
);
ALTER TABLE runs ADD COLUMN IF NOT EXISTS project text NOT NULL DEFAULT '';
ALTER TABLE runs ADD COLUMN IF NOT EXISTS artifact jsonb;
CREATE TABLE IF NOT EXISTS command_review_settings (
    singleton boolean PRIMARY KEY CHECK (singleton),
    enabled boolean NOT NULL DEFAULT false
);
INSERT INTO command_review_settings (singleton) VALUES (true) ON CONFLICT DO NOTHING;

CREATE TABLE IF NOT EXISTS command_block_rules (
    id text PRIMARY KEY,
    pattern text NOT NULL,
    reason text NOT NULL
);
INSERT INTO command_block_rules (id, pattern, reason) VALUES
('privilege', $$((^|[[:space:];|&])([^[:space:]]*/)?(sudo|su|doas|pkexec)([[:space:]]|$))$$, 'Privilege escalation'),
('shell', $$((^|[[:space:];|&])([^[:space:]]*/)?(sh|bash|dash|zsh|fish|ksh|ash)([[:space:]]|$))$$, 'General-purpose shell'),
('shell_syntax', $$[;&|<>`]|\$\($$, 'Shell chaining, redirects or substitution'),
('delete', $$((^|[[:space:];|&])([^[:space:]]*/)?(rm|rmdir|shred|unlink)([[:space:]]|$))$$, 'File deletion or shredding'),
('disk', $$((^|[[:space:];|&])([^[:space:]]*/)?(dd|wipefs|blkdiscard|sfdisk|fdisk|parted|sgdisk|mkfs([.][[:alnum:]_-]+)?|mkswap)([[:space:]]|$))$$, 'Disk or filesystem modification'),
('mount', $$((^|[[:space:];|&])([^[:space:]]*/)?(mount|umount|pivot_root|chroot|losetup|swapon|swapoff)([[:space:]]|$))$$, 'Mount or filesystem boundary changes'),
('power', $$((^|[[:space:];|&])([^[:space:]]*/)?(shutdown|reboot|halt|poweroff|kexec)([[:space:]]|$))$$, 'Host shutdown or boot changes'),
('services', $$((^|[[:space:];|&])([^[:space:]]*/)?(systemctl|service|rc-service|update-rc[.]d|loginctl)([[:space:]]|$))$$, 'Host service administration'),
('signals', $$((^|[[:space:];|&])([^[:space:]]*/)?(kill|pkill|killall)([[:space:]]|$))$$, 'Process termination'),
('permissions', $$((^|[[:space:];|&])([^[:space:]]*/)?(chmod|chown|chgrp|setfacl|setcap|chattr)([[:space:]]|$))$$, 'Permission or ownership changes'),
('accounts', $$((^|[[:space:];|&])([^[:space:]]*/)?(useradd|userdel|usermod|groupadd|groupdel|passwd|chpasswd|visudo)([[:space:]]|$))$$, 'System user or credential changes'),
('network', $$((^|[[:space:];|&])([^[:space:]]*/)?(iptables|ip6tables|nft|ufw|firewall-cmd|ifconfig|route|netplan)([[:space:]]|$))$$, 'Host networking or firewall administration'),
('kernel', $$((^|[[:space:];|&])([^[:space:]]*/)?(sysctl|modprobe|insmod|rmmod|depmod)([[:space:]]|$))$$, 'Kernel configuration'),
('packages', $$((^|[[:space:];|&])([^[:space:]]*/)?(apt|apt-get|dpkg|dnf|yum|rpm|pacman|apk|zypper)[[:space:]]+(.*[[:space:]])?(install|remove|purge|upgrade|dist-upgrade|erase|update)([[:space:]]|$))$$, 'System package changes'),
('container_admin', $$((^|[[:space:];|&])([^[:space:]]*/)?(docker|podman|kubectl|ctr|nerdctl)[[:space:]]+(.*[[:space:]])?(prune|rm|rmi|delete|exec|run|apply|stop|kill|down)([[:space:]]|$))$$, 'Container or cluster administration'),
('git_destructive', $$((^|[[:space:];|&])([^[:space:]]*/)?git[[:space:]]+(.*[[:space:]])?(reset[[:space:]]+--hard|clean[[:space:]]+[^[:space:]]*-f|push[[:space:]].*--force)([[:space:]]|$))$$, 'Destructive Git operation'),
('protected_paths', $$/(etc/(shadow|sudoers)|root/|proc/sys/|sys/|dev/(sd|nvme|vd)|var/run/docker[.]sock)$$, 'Protected host path'),
('remote_shell', $$((^|[[:space:];|&])([^[:space:]]*/)?(ssh|scp|sftp|telnet|nc|ncat|socat)([[:space:]]|$))$$, 'Remote access or network relay')
ON CONFLICT (id) DO UPDATE SET pattern=EXCLUDED.pattern, reason=EXCLUDED.reason;

CREATE TABLE IF NOT EXISTS command_block_verdicts (
    fingerprint text PRIMARY KEY,
    reason text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS skills (
    id text PRIMARY KEY,
    name text NOT NULL,
    triggers text NOT NULL DEFAULT '',
    instructions text NOT NULL,
    enabled boolean NOT NULL DEFAULT true
);
CREATE TABLE IF NOT EXISTS skill_supervisor_settings (
    singleton boolean PRIMARY KEY CHECK (singleton),
    use_run_model boolean NOT NULL DEFAULT false
);
INSERT INTO skill_supervisor_settings (singleton) VALUES (true) ON CONFLICT DO NOTHING;
CREATE TABLE IF NOT EXISTS native_checkpoints (
    run_id text PRIMARY KEY REFERENCES runs(id) ON DELETE CASCADE,
    state jsonb NOT NULL,
    pending boolean NOT NULL DEFAULT false
);
ALTER TABLE skills ADD COLUMN IF NOT EXISTS room text NOT NULL DEFAULT '';
ALTER TABLE runs ADD COLUMN IF NOT EXISTS room text NOT NULL DEFAULT '';
ALTER TABLE skill_supervisor_settings ADD COLUMN IF NOT EXISTS enabled boolean NOT NULL DEFAULT true;
CREATE TABLE IF NOT EXISTS custom_agents (
    id text PRIMARY KEY,
    name text NOT NULL,
    prompt text NOT NULL,
    mode text NOT NULL CHECK (mode IN ('always','on_request','disabled'))
);
CREATE TABLE IF NOT EXISTS skill_sources (
    id text PRIMARY KEY,
    name text NOT NULL,
    room text NOT NULL DEFAULT '',
    url text NOT NULL DEFAULT '',
    revision text NOT NULL DEFAULT '',
    status text NOT NULL DEFAULT 'Waiting to import',
    checked_at timestamptz,
    enabled boolean NOT NULL DEFAULT true,
    entries jsonb NOT NULL DEFAULT '[]'::jsonb
);

CREATE TABLE IF NOT EXISTS project_policy (
    singleton boolean PRIMARY KEY CHECK (singleton),
    auto_approve boolean NOT NULL DEFAULT false
);

CREATE TABLE IF NOT EXISTS run_collaborators (
    id bigserial PRIMARY KEY,
    run_id text NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
    name text NOT NULL,
    objective text NOT NULL,
    status text NOT NULL DEFAULT 'queued',
    result text NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS run_collaborators_queue ON run_collaborators(status, id);
CREATE INDEX IF NOT EXISTS run_collaborators_run ON run_collaborators(run_id, id);

ALTER TABLE runs ADD COLUMN IF NOT EXISTS effort text NOT NULL DEFAULT '';
ALTER TABLE runs ADD COLUMN IF NOT EXISTS name text NOT NULL DEFAULT '';

CREATE TABLE IF NOT EXISTS custom_providers (
    id text PRIMARY KEY REFERENCES provider_settings(id) ON DELETE CASCADE,
    name text NOT NULL,
    effort_format text NOT NULL DEFAULT ''
);

ALTER TABLE runs ADD COLUMN IF NOT EXISTS agent_runtime_session text;

ALTER TABLE runs ADD COLUMN IF NOT EXISTS agent_runtime_skills text[] NOT NULL DEFAULT '{}';

-- Upgrade prior runtime rows while keeping the release-candidate columns for rollback.
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM information_schema.columns
               WHERE table_schema = current_schema() AND table_name = 'runs' AND column_name = 'opencode_session') THEN
        EXECUTE 'UPDATE runs SET agent_runtime_session=opencode_session WHERE agent_runtime_session IS NULL AND opencode_session IS NOT NULL';
    END IF;
    IF EXISTS (SELECT 1 FROM information_schema.columns
               WHERE table_schema = current_schema() AND table_name = 'runs' AND column_name = 'opencode_skills') THEN
        EXECUTE 'UPDATE runs SET agent_runtime_skills=opencode_skills WHERE agent_runtime_skills=ARRAY[]::text[] AND cardinality(opencode_skills)>0';
    END IF;
END $$;
UPDATE runs SET task=jsonb_set(task, '{worker}', '"agent_runtime"') WHERE task->>'worker'='opencode';

-- Existing installations created these foreign keys without cascade.
DO $$
DECLARE
    child_table text;
    child_constraint text;
BEGIN
    FOREACH child_table IN ARRAY ARRAY['events', 'native_checkpoints', 'run_collaborators'] LOOP
        child_constraint := child_table || '_run_id_fkey';
        IF EXISTS (
            SELECT 1 FROM pg_constraint
            WHERE conrelid=to_regclass(child_table) AND conname=child_constraint AND confdeltype <> 'c'
        ) THEN
            EXECUTE format(
                'ALTER TABLE %I DROP CONSTRAINT %I, ADD CONSTRAINT %I FOREIGN KEY (run_id) REFERENCES runs(id) ON DELETE CASCADE',
                child_table, child_constraint, child_constraint
            );
        END IF;
    END LOOP;
END $$;

CREATE TABLE IF NOT EXISTS notifications (
    id bigserial PRIMARY KEY,
    run_id text NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
    kind text NOT NULL,
    body text NOT NULL,
    read boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS notifications_run_id ON notifications(run_id, id DESC);
CREATE INDEX IF NOT EXISTS notifications_unread ON notifications(read, created_at DESC);

ALTER TABLE runs ADD COLUMN IF NOT EXISTS agent text NOT NULL DEFAULT '';

CREATE TABLE IF NOT EXISTS push_subscriptions (
    id text PRIMARY KEY,
    endpoint text NOT NULL UNIQUE,
    p256dh text NOT NULL,
    auth text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);

ALTER TABLE notifications ALTER COLUMN run_id DROP NOT NULL;
ALTER TABLE notifications ADD COLUMN IF NOT EXISTS slack_pending boolean NOT NULL DEFAULT false;
CREATE TABLE IF NOT EXISTS gmail_seen (id text PRIMARY KEY);
