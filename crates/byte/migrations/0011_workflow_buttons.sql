ALTER TABLE module_workflows ADD COLUMN button_label TEXT CHECK(
    button_label IS NULL OR (kind=1 AND length(CAST(button_label AS BLOB)) BETWEEN 1 AND 64)
);
