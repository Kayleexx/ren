ALTER TABLE agents ADD COLUMN avatar INTEGER NOT NULL DEFAULT 0;
UPDATE agents SET avatar = (random() & 1048575) % 8
    | (((random() & 1048575) % 6) << 8)
    | (((random() & 1048575) % 3) << 16);
