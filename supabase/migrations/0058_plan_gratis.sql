-- Cupos de archivos a medida del plan del proyecto de Supabase.
-- En el plan Free, Storage da 1 GB para TODO el proyecto, y los cupos anteriores (2 GB de mundos por cuenta, 500
-- capturas de 15 MB y 100 clips de 50 MB) dejaban que una sola cuenta lo llenara. Desde acá los topes viven en una
-- fila de private.storage_limits y se cambian sin tocar código:
--   update private.storage_limits set total_bytes = ..., world_saves_bytes = ... where id;
-- total_bytes es un tope para todos los buckets juntos: al llegar, nadie puede subir más (el resto sigue andando).
-- Los valores iniciales son para el plan Free; al pasar a un plan mayor se suben con ese update. Con una columna en
-- null ese tope no se aplica; sin la fila valen los topes de antes (0014).

create table if not exists private.storage_limits (
  id boolean primary key default true check (id),
  total_bytes bigint check (total_bytes >= 0),
  world_saves_bytes bigint check (world_saves_bytes >= 0),
  screenshots_bytes bigint check (screenshots_bytes >= 0),
  screenshots_files integer check (screenshots_files >= 0),
  clips_bytes bigint check (clips_bytes >= 0),
  clips_files integer check (clips_files >= 0),
  updated_at timestamptz not null default now()
);
alter table private.storage_limits enable row level security;
revoke all on private.storage_limits from public, anon, authenticated;

insert into private.storage_limits (id, total_bytes, world_saves_bytes, screenshots_bytes, screenshots_files, clips_bytes, clips_files)
values (true, 900 * 1024 * 1024, 50 * 1024 * 1024, 25 * 1024 * 1024, 60, 50 * 1024 * 1024, 10)
on conflict (id) do nothing;

-- Mismo control que 0014 (una escritura por usuario y bucket a la vez, rango de nombres con el índice de Storage),
-- con los topes leídos de la tabla y, antes, el tope del proyecto entero.
create or replace function private.storage_quota_before() returns trigger
language plpgsql security definer set search_path = '' as $function$
declare
  v_owner text := (storage.foldername(new.name))[1];
  v_size bigint;
  v_old_id uuid;
  v_used bigint;
  v_files integer;
  v_total bigint;
  lim private.storage_limits;
begin
  v_size := coalesce((new.metadata ->> 'size')::bigint, 0);
  if tg_op = 'UPDATE' then
    -- Un cambio que no mueve el archivo ni lo agranda (fechas, metadatos) no se controla.
    if new.bucket_id = old.bucket_id and new.name = old.name
       and v_size <= coalesce((old.metadata ->> 'size')::bigint, 0) then
      return new;
    end if;
    v_old_id := old.id;
  end if;
  select * into lim from private.storage_limits where id;

  -- Tope del proyecto: todos los buckets juntos, de a una escritura a la vez para que dos subidas no pasen juntas.
  if lim.total_bytes is not null then
    perform pg_advisory_xact_lock(hashtext('venus-storage-total'));
    select coalesce(sum(coalesce((o.metadata ->> 'size')::bigint, 0)), 0)
      into v_total
      from storage.objects o
     where o.id is distinct from v_old_id;
    if v_total + v_size > lim.total_bytes then
      raise exception 'storage_quota_exceeded' using errcode = '42501';
    end if;
  end if;

  if new.bucket_id not in ('world-saves', 'screenshots', 'clips') then
    return new;
  end if;
  if new.bucket_id <> 'world-saves' and coalesce(array_length(storage.foldername(new.name), 1), 0) <> 1 then
    raise exception 'storage_bad_path' using errcode = '42501';
  end if;
  -- De a una escritura por usuario y bucket: las subidas en paralelo no pasan juntas la cuota.
  perform pg_advisory_xact_lock(hashtext('venus-storage:' || new.bucket_id || ':' || coalesce(v_owner, '')));
  -- Lo que ya hay en su carpeta, sin el archivo que se pisa o se mueve (rango de nombres: usa el índice de Storage).
  select coalesce(sum(coalesce((o.metadata ->> 'size')::bigint, 0)), 0), count(*)
    into v_used, v_files
    from storage.objects o
   where o.bucket_id = new.bucket_id
     and o.name collate "C" >= (v_owner || '/')
     and o.name collate "C" < (v_owner || '0')
     and o.name <> new.name
     and o.id is distinct from v_old_id;
  if (new.bucket_id = 'world-saves' and v_used + v_size > coalesce(lim.world_saves_bytes, 2147483648))
     or (new.bucket_id = 'screenshots' and (v_files >= coalesce(lim.screenshots_files, 500)
          or (lim.screenshots_bytes is not null and v_used + v_size > lim.screenshots_bytes)))
     or (new.bucket_id = 'clips' and (v_files >= coalesce(lim.clips_files, 100)
          or (lim.clips_bytes is not null and v_used + v_size > lim.clips_bytes))) then
    raise exception 'storage_quota_exceeded' using errcode = '42501';
  end if;
  return new;
end $function$;

revoke all on function private.storage_quota_before() from public, anon, authenticated;
