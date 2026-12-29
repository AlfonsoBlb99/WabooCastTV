# WabooCast · Revisión del 29 de diciembre de 2026

## Alcance

Un agente independiente sin historial revisó los controles de Rust, web y Android a partir del código local. La revisión fue estática y defensiva. Las comprobaciones posteriores se realizaron con instancias locales aisladas, pruebas automatizadas y una TV simulada. No se realizó una prueba de intrusión externa ni una auditoría exhaustiva de dependencias.

## Informe del revisor y resolución

| Prioridad | Recomendación | Implementación y límites |
| --- | --- | --- |
| Alta | Evitar credenciales de sesión en URL de WebSocket y medios | La web solicita un permiso mediante POST autenticado. Cada conexión WebSocket usa un permiso de un solo uso, válido durante 30 segundos. Las peticiones de rango pueden reutilizar durante cuatro horas un permiso ligado al UUID del vídeo. Se verifica la sesión de origen en cada uso. El almacén conserva hasta 512 permisos. El servidor rechaza el token de sesión en la URL. |
| Alta | Priorizar HTTPS y WSS en Android | Se rechazan direcciones HTTP públicas explícitas y URL con credenciales, se impide cambiar de protocolo por redirección y se restringe el envío del token al origen configurado. La clasificación de nombres locales es sintáctica. No verifica la IP tras resolver DNS. El descubrimiento y HTTP local siguen sin cifrar. |
| Media | Limitar el alcance de la página web | La política CSP restringe las conexiones al mismo origen y bloquea marcos, objetos y cambios de URL base. La página desactiva el envío del referente. |

FFmpeg y FFprobe usan una lista limitada a archivos y tuberías en la lectura principal, las miniaturas y los subtítulos. Esta medida no aísla los procesos del sistema de archivos. Se corrigió asimismo la lectura del prefijo de rangos HTTP para comparar bytes sin cortar caracteres UTF-8.

## Verificación y límites pendientes

- Rust pasó 89 pruebas, incluida la autorización de lecturas, rechazo de credenciales incorrectas y reutilización de permisos WebSocket.
- Web pasó 12 pruebas. Chrome reprodujo dos películas locales y sincronizó posición y pausa con una TV simulada. Se verificó la carga de un SRT y el ajuste de desfase.
- Android pasó 36 pruebas unitarias, compilación debug y lint con 19 advertencias. No se probó este APK en el dispositivo físico.
- En Chrome se verificó el inicio de clips sintéticos de cinco segundos en MP4, MOV, TS, M2TS, MTS, MPG, MPEG, VOB, WMV, ASF, FLV, OGV, 3GP y 3G2. El selector y los tipos MIME ahora incluyen estos formatos. El códec, el perfil y las pistas determinan si se necesita conversión. No se verificaron todas las combinaciones, discos con menús, DRM, imágenes ISO ni listas de reproducción de red.
- Los permisos de vídeo siguen presentes en las URL. No registrar consultas completas. Tras cuatro horas puede ser necesaria una recarga para nuevos rangos. La revocación impide nuevas solicitudes y no interrumpe por sí sola un flujo ya abierto.
- No exponer el servidor HTTP directamente a Internet. Para uso remoto, utilizar un túnel privado o un proxy HTTPS de confianza con WebSocket. El servidor no aprovisiona certificados automáticamente.
