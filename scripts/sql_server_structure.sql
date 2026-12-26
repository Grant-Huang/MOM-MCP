/* 导出 SQL Server 的表结构，供起草 MOM-MCP 只读映射。
   - 只查询系统目录，不读任何业务记录，不修改数据库。适用于 SQL Server 2012 及以上版本。
   - 在业务数据库（不是 master）中运行，把唯一的结果集另存为 CSV（UTF-8）。
   - 发出之前请先浏览一遍：表名、字段名和字段说明会包含在内。
   - 如果只想导出部分表，修改下面两个筛选条件，% 表示全部。 */
SET NOCOUNT ON;
SET TRANSACTION ISOLATION LEVEL READ UNCOMMITTED; -- 只涉及系统目录，避免等待业务锁
DECLARE @schema nvarchar(128) = N'%', @table nvarchar(128) = N'%';

-- 系统目录与业务库的排序规则可能不同，合并结果前统一转换
WITH objects AS (
    SELECT o.object_id, o.type, s.name COLLATE DATABASE_DEFAULT AS schema_name, o.name COLLATE DATABASE_DEFAULT AS object_name
    FROM sys.objects o JOIN sys.schemas s ON s.schema_id = o.schema_id
    WHERE o.type IN ('U', 'V') AND o.is_ms_shipped = 0
      AND s.name COLLATE DATABASE_DEFAULT LIKE @schema AND o.name COLLATE DATABASE_DEFAULT LIKE @table
), result AS (
    -- 数据库整体情况：决定驱动版本、时区和一致性读取方式
    SELECT 'database' AS section, N'' AS schema_name, N'' AS object_name, 0 AS position,
        v.name COLLATE DATABASE_DEFAULT AS name, v.value COLLATE DATABASE_DEFAULT AS detail
    FROM sys.databases d
    CROSS APPLY (VALUES
        (N'product_version', CONVERT(nvarchar(400), SERVERPROPERTY('ProductVersion'))),
        (N'edition', CONVERT(nvarchar(400), SERVERPROPERTY('Edition'))),
        (N'compatibility_level', CONVERT(nvarchar(400), d.compatibility_level)),
        (N'collation', CONVERT(nvarchar(400), d.collation_name)),
        (N'snapshot_isolation', CONVERT(nvarchar(400), d.snapshot_isolation_state_desc)),
        (N'read_committed_snapshot', CONVERT(nvarchar(400), d.is_read_committed_snapshot_on)),
        (N'updateability', CONVERT(nvarchar(400), DATABASEPROPERTYEX(d.name, 'Updateability'))),
        (N'server_utc_offset', RIGHT(CONVERT(nvarchar(40), SYSDATETIMEOFFSET(), 121), 6))
    ) v(name, value)
    WHERE d.database_id = DB_ID()
    UNION ALL
    -- 表和视图。行数是系统目录中的估计值，用于判断数据量
    SELECT CASE o.type WHEN 'U' THEN 'table' ELSE 'view' END, o.schema_name, o.object_name, 0, N'approximate_rows',
        (SELECT CONVERT(nvarchar(400), SUM(p.rows)) COLLATE DATABASE_DEFAULT FROM sys.partitions p
         WHERE p.object_id = o.object_id AND p.index_id IN (0, 1))
    FROM objects o
    UNION ALL
    -- 字段及类型。长度和精度沿用系统目录的写法，-1 表示 max
    SELECT 'column', o.schema_name, o.object_name, c.column_id, c.name COLLATE DATABASE_DEFAULT,
        TYPE_NAME(c.system_type_id) COLLATE DATABASE_DEFAULT + N'; length ' + CONVERT(nvarchar(10), c.max_length)
        + N'; precision ' + CONVERT(nvarchar(10), c.precision) + N'; scale ' + CONVERT(nvarchar(10), c.scale)
        + CASE c.is_nullable WHEN 1 THEN N'; nullable' ELSE N'; not null' END
        + CASE c.is_computed WHEN 1 THEN N'; computed' ELSE N'' END
    FROM objects o JOIN sys.columns c ON c.object_id = o.object_id
    UNION ALL
    -- 表和字段的说明（如果建库时填写过）
    SELECT 'description', o.schema_name, o.object_name, e.minor_id, ISNULL(c.name, N'') COLLATE DATABASE_DEFAULT, CONVERT(nvarchar(4000), e.value) COLLATE DATABASE_DEFAULT
    FROM objects o JOIN sys.extended_properties e ON e.class = 1 AND e.major_id = o.object_id AND e.name = N'MS_Description'
    LEFT JOIN sys.columns c ON c.object_id = o.object_id AND c.column_id = e.minor_id
    UNION ALL
    -- 主键和索引，每个索引字段一行
    SELECT CASE i.is_primary_key WHEN 1 THEN 'primary_key' ELSE 'index' END, o.schema_name, o.object_name,
        k.key_ordinal, c.name COLLATE DATABASE_DEFAULT, i.name COLLATE DATABASE_DEFAULT + CASE i.is_unique WHEN 1 THEN N'; unique' ELSE N'' END
    FROM objects o JOIN sys.indexes i ON i.object_id = o.object_id
    JOIN sys.index_columns k ON k.object_id = i.object_id AND k.index_id = i.index_id AND k.key_ordinal > 0
    JOIN sys.columns c ON c.object_id = k.object_id AND c.column_id = k.column_id
    UNION ALL
    -- 外键，用于判断表之间如何关联
    SELECT 'foreign_key', o.schema_name, o.object_name, f.constraint_column_id, c.name COLLATE DATABASE_DEFAULT,
        (OBJECT_SCHEMA_NAME(f.referenced_object_id) + N'.' + OBJECT_NAME(f.referenced_object_id) + N'.' + r.name) COLLATE DATABASE_DEFAULT
    FROM objects o JOIN sys.foreign_key_columns f ON f.parent_object_id = o.object_id
    JOIN sys.columns c ON c.object_id = f.parent_object_id AND c.column_id = f.parent_column_id
    JOIN sys.columns r ON r.object_id = f.referenced_object_id AND r.column_id = f.referenced_column_id
)
SELECT section, schema_name, object_name, position, name, detail
FROM result
ORDER BY schema_name, object_name, section, position, detail;
