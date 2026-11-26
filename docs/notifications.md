# Notificaciones (`maestro-notify`)

`maestro-notify` envía avisos por **ntfy** usando únicamente campos tipados de `NotifyEvent`, sin exponer secretos, prompts ni rutas en los mensajes ni en el event log.

## 1. Configuración (`notify.toml`)

Cada perfil mantiene su propio archivo fuera del repositorio:

```text
~/.config/maestro/<profile>/notify.toml
```

- El directorio se crea con permisos `0700` y el archivo con `O_CREAT | O_EXCL` y modo `0600`.
- Si `notify.toml` existe con permisos accesibles por grupo u otros (`mode & 0o077 != 0`), `load_or_init` falla con `CONFIG_INVALID` indicando ejecutar `chmod 600 <ruta>` y no envía nada.
- Un perfil (`work`) nunca lee ni reutiliza el `notify.toml` del otro (`personal`).
- El tópico se genera en el primer uso con 128 bits aleatorios de `getrandom` (`mae-<32 hex>`), nunca derivado del perfil ni del proyecto.
- `server` por defecto es `https://ntfy.sh`. Se exige `https://`, salvo `http://127.0.0.1` o `http://localhost` (para pruebas locales).
- `token` (opcional, para servidor propio) se envía como `Authorization: Bearer <token>` y se redacta como `***` en `Debug`, junto con el tópico.
- Campos deprecados e ignorados: `ProfileConfig.ntfy_topic_prefix`, `ProjectConfig.notify.ntfy_topic` y `router.on_fallback.notify.topic`.

## 2. Niveles de detalle y renderizado

- `work` usa `detail = "minimal"` por defecto (decisión D2: no envía nombres de proyecto ni workflow a `ntfy.sh`).
- `personal` usa `detail = "names"` por defecto.
- El título es `maestro - <profile>` (solo ASCII para la cabecera HTTP `Title`) y el cuerpo tiene un máximo de 200 caracteres:

| Kind | Priority | Cuerpo (`minimal`) | `names` agrega |
|---|---|---|---|
| `Fallback` | `high` | `fallback claude→agy en <step> (QUOTA_EXHAUSTED) · job <job>` | proyecto · workflow |
| `WaitingApproval` | `high` | `aprobación pendiente <approval_id>` | proyecto · workflow |
| `JobBlocked` | `high` | `job <job> bloqueado en <step>: <CODE>` | proyecto · workflow |
| `JobDone` | `low` | `job <job> terminado · <tokens> tokens` | proyecto · workflow |
| `Test` | `default` | `maestro <profile>: prueba ok` | — |

## 3. Transporte y reintentos

- `UreqTransport` usa `ureq` con timeout de 5 segundos.
- `NtfyNotifier` realiza **1 reintento** ante error de transporte o respuesta `5xx`, y devuelve `ErrorCode::Network` si vuelve a fallar.
- Durante `maestro run`, un fallo de ntfy se registra como `Warning` y no detiene el job.
- `maestro notify test` envía un evento `Test` e imprime la URL de suscripción únicamente por `stdout`.
