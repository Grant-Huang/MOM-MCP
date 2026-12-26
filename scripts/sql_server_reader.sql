/* 为 MOM-MCP 建立只读账号和专用架构，由客户的数据库管理员在业务数据库中运行。
   - 账号只能查询专用架构中的视图，不能访问原表。需要开放哪些字段，由客户在视图中决定。
   - 视图和原表须属于同一所有者（通常是 dbo），否则查询视图时会提示没有原表权限。
   - 需要能创建登录名和架构的权限。运行前修改下面三项。带有真实密码的脚本不要保存或发送。
   - 如果连接的是可用性组的只读副本，在主副本上运行，登录名还须以相同 SID 在副本上建立。 */
SET NOCOUNT ON;
DECLARE @login sysname = N'<登录名>', @password nvarchar(128) = N'<密码>', @schema sysname = N'mom_read';

IF @login LIKE N'<%' OR @password LIKE N'<%' THROW 50000, N'请先填写登录名和密码。', 1;
IF DB_NAME() IN (N'master', N'model', N'msdb', N'tempdb') THROW 50000, N'请在业务数据库中运行，不要在系统库中运行。', 1;
IF SUSER_ID(@login) IS NOT NULL OR USER_ID(@login) IS NOT NULL THROW 50000, N'登录名或用户已存在，请换一个专用名称。', 1;
IF SCHEMA_ID(@schema) IS NOT NULL THROW 50000, N'专用架构已存在，请先核对其中的内容。', 1;

DECLARE @sql nvarchar(max) =
      N'CREATE LOGIN ' + QUOTENAME(@login) + N' WITH PASSWORD = N''' + REPLACE(@password, N'''', N'''''') + N''';'
    + N'CREATE USER ' + QUOTENAME(@login) + N' FOR LOGIN ' + QUOTENAME(@login) + N';';
EXEC sys.sp_executesql @sql;
SET @sql = N'CREATE SCHEMA ' + QUOTENAME(@schema) + N' AUTHORIZATION dbo;';
EXEC sys.sp_executesql @sql;
SET @sql = N'GRANT SELECT ON SCHEMA::' + QUOTENAME(@schema) + N' TO ' + QUOTENAME(@login) + N';';
EXEC sys.sp_executesql @sql;

-- 以新账号的身份核对。应当没有结果：任何一行都表示它能访问专用架构以外的表，或能修改数据。
-- 这类权限通常来自 public 角色，请先收回。
SET @sql = N'EXECUTE AS USER = N''' + REPLACE(@login, N'''', N'''''') + N''';
SELECT s.name AS schema_name, o.name AS object_name, p.permission_name
FROM sys.objects o JOIN sys.schemas s ON s.schema_id = o.schema_id
CROSS JOIN (VALUES (N''SELECT''), (N''INSERT''), (N''UPDATE''), (N''DELETE'')) p(permission_name)
WHERE o.type IN (''U'', ''V'') AND o.is_ms_shipped = 0
  AND HAS_PERMS_BY_NAME(QUOTENAME(s.name) + N''.'' + QUOTENAME(o.name), ''OBJECT'', p.permission_name) = 1
  AND NOT (s.name = @schema AND p.permission_name = N''SELECT'');
REVERT;';
EXEC sys.sp_executesql @sql, N'@schema sysname', @schema = @schema;

/* 建议另行开启快照隔离，使一次回答中的几条查询看到同一时刻的数据。它会增加 tempdb 的使用，请先评估：
   ALTER DATABASE [业务数据库] SET ALLOW_SNAPSHOT_ISOLATION ON; */
