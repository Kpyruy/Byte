ALTER TABLE module_pins ADD COLUMN generation INTEGER NOT NULL DEFAULT 0 CHECK(generation>=0);

CREATE TABLE module_workflows (
    id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))) CHECK(length(id)=32),
    module TEXT NOT NULL REFERENCES module_pins(name),
    generation INTEGER NOT NULL,
    version INTEGER NOT NULL,
    account INTEGER NOT NULL,
    chat INTEGER NOT NULL,
    deadline INTEGER NOT NULL,
    kind INTEGER NOT NULL CHECK(kind IN (0,1)),
    step INTEGER NOT NULL DEFAULT 0 CHECK(step IN (0,1,2)),
    send INTEGER NOT NULL DEFAULT 0 CHECK(send IN (0,1,2)),
    body TEXT NOT NULL CHECK(length(CAST(body AS BLOB)) BETWEEN 1 AND 2048),
    response TEXT CHECK(length(CAST(response AS BLOB)) BETWEEN 1 AND 2048)
) STRICT;

CREATE INDEX module_workflow_deadline ON module_workflows(deadline, id);
CREATE INDEX module_workflow_owner ON module_workflows(module, account);

CREATE TRIGGER byte_module_replaced AFTER UPDATE OF active, enabled ON local_modules
WHEN old.active IS NOT new.active OR old.enabled <> new.enabled BEGIN
    UPDATE module_pins SET generation=generation+1 WHERE name=new.name;
    DELETE FROM module_workflows WHERE module=new.name;
END;

CREATE TRIGGER byte_module_purged AFTER DELETE ON local_modules BEGIN
    UPDATE module_pins SET generation=generation+1 WHERE name=old.name;
    DELETE FROM module_workflows WHERE module=old.name;
END;

CREATE TRIGGER byte_publisher_revoked AFTER UPDATE OF revoked ON module_publishers
WHEN new.revoked <> old.revoked BEGIN
    UPDATE module_pins SET generation=generation+1 WHERE publisher=new.key;
    DELETE FROM module_workflows
        WHERE module IN (SELECT name FROM module_pins WHERE publisher=new.key);
END;
