-- 0001 compared tenant IDs with task IDs. Enforce the actual ownership pair.
ALTER TABLE tasks ADD CONSTRAINT tasks_tenant_id_id_key UNIQUE (tenant_id, id);

ALTER TABLE task_events
    DROP CONSTRAINT task_events_tenant_id_fkey,
    DROP CONSTRAINT task_events_task_id_fkey,
    ADD CONSTRAINT task_events_tenant_task_fkey
        FOREIGN KEY (tenant_id, task_id) REFERENCES tasks (tenant_id, id);
