<div align="center">

# Answer Autopilot

**Motor de tutoría de inglés con IA 24/7 verdaderamente desatendido para WeCom Desktop**

*Trata la ventana de WeCom como una CPU de un solo núcleo: planificación cooperativa estilo FreeRTOS × visión Win32 en segundo plano cero intrusiva × separación de tinta roja con primeros planos × verificación antialucinaciones multimodelo × backend nativo puro en Rust*

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Backend-Rust%202024-orange.svg)](rust/)
[![Platform](https://img.shields.io/badge/Platform-Windows-0078D6.svg)](#inicio-rápido)
[![WeCom](https://img.shields.io/badge/Automation-Zero--Intrusive%20Win32-2ea44f.svg)](#1-motor-visual-win32-en-segundo-plano-cero-intrusivo)

<p align="center">
  <a href="README.md">简体中文</a> ·
  <a href="README.en.md">English</a> ·
  <b>Español</b> ·
  <a href="README.fr.md">Français</a> ·
  <a href="README.ru.md">Русский</a> ·
  <a href="README.ar.md">العربية</a>
</p>

</div>

---

> **Esto no es un chatbot de demostración que llama a una API: es un sistema de producción desatendido en Rust nativo puro, forjado en grupos reales de tutoría de alto tráfico.**
>
> No intercepta protocolos, no roba el foco del escritorio ni toca el portapapeles. Lee fotos de exámenes llenos de anotaciones en rojo y negro, recoge mensajes de alumnos con apodos solo de emojis/iconos, abre tarjetas de historiales reenviados, analiza ensayos en `.docx`/`.pdf`, alinea preguntas con exámenes originales, ejecuta revisiones semánticas a ciegas y veredictos por mayoría de 3 votos — e incluye **control remoto móvil por LAN**, **guardianes de autorrecuperación**, **alertas por correo anonimizadas**, **archivado automático en Git** y una completa **cadena de ingeniería AI-Native con verificación por niveles, puerta de privacidad, benchmarks y rollback seguro**.
>
> Si te apasionan la **automatización de escritorio Windows sin intrusión**, la **visión multimodal para exámenes manuscritos**, la **ingeniería de LLM en producción sin alucinaciones** o **Rust nativo (Edition 2024)**, ¡regálanos una **⭐ Star**!

---

## Arquitectura general

```mermaid
flowchart LR
    subgraph W["① Capa de ventana cero intrusiva (Win32 PrintWindow + PostMessage)"]
        A["Escaneo cada 4s<br/>Interrupción por insignia roja"] --> B["Planificador estilo FreeRTOS<br/>E/S multigrupo y envejecimiento"]
        B --> C["Diseño dinámico y cursor de lectura<br/>Citas / Retirados / Apodos visuales / Docs"]
    end

    subgraph V["② Capa de visión y evidencia (Rust Vision + U2-Flash + Banco FTS5)"]
        C --> D["Emparejamiento de originales HD<br/>Autorrotación y doble columna"]
        D --> E["Separación de tinta por histéresis<br/>Inpainting + primeros planos"]
        E --> F["Búsqueda escalonada de exámenes<br/>Banco FTS5 → Búsqueda → Borrado manual"]
    end

    subgraph M["③ Planificación y verificación multimodelo (Ollama + DeepSeek)"]
        F --> G["Ollama local: 9 intenciones<br/>JSON Schema estricto"]
        G --> H["Enrutamiento DeepSeek<br/>Skills del curso ANSWER"]
        H --> I["Bucle antialucinaciones<br/>Opciones / Género / Revisión ciega / 3 votos"]
    end

    subgraph O["④ Entrega humanizada, operaciones e ingeniería"]
        I --> J["Entrega segmentada por turnos<br/>Humanización + interrupción al completar"]
        J --> K["Panel web sin dependencias<br/>Control móvil / Correo / Rollback seguro"]
    end
```

---

## 8 puntos clave por los que merece una Star

### 1. Motor visual Win32 en segundo plano cero intrusivo
- **Sin interrumpir tu trabajo diario**: Usa `PrintWindow` para capturar y `PostMessage` para clics/escritura/desplazamiento en segundo plano. **Nunca roba el foco, nunca ocupa ratón ni teclado y nunca toca el portapapeles**, sin inyección DLL ni hooks de protocolo.
- **Sin coordenadas fijas**: Detecta dinámicamente cabecera, barra lateral, área de chat, color de fondo y caja de entrada en cada fotograma, adaptándose a cualquier tamaño de ventana y múltiples escalas DPI.
- **Barreras de seguridad estrictas**: Verifica el título exacto del grupo antes de enviar y consulta el registro de envíos + historial tras cualquier interrupción (nunca duplica ni pierde fragmentos).

### 2. Planificador cooperativo de ventanas estilo FreeRTOS
La ventana de WeCom funciona como una **CPU de un solo núcleo**, mientras las llamadas a modelos se ejecutan en paralelo:
- **Tareas con prioridad**: Cada grupo tiene tareas independientes `read` (periódica) y `send` (por eventos), además de una tarea global `context` para subir en el historial y recuperar enunciados faltantes.
- **Insignias de no leídos como interrupciones de hardware**: Cada 4 segundos escanea sin hacer clic, detectando insignias rojas y vistas previas `[N mensajes]` en grupos silenciados.
- **Envejecimiento anti-inanición y aislamiento de fallos**: Promueve tareas en espera para evitar bloqueos; los errores de lectura o envío retroceden de forma aislada.
- **Motor completo de mensajería**: Espera carga perezosa al desplazarse, protege contra fechas erróneas, tolera ruido OCR, **recoge mensajes de apodos solo visuales/emojis**, gestiona mensajes retirados y citas, **abre historiales reenviados** y **extrae texto de archivos `.docx` / `.pdf` / `.txt`**.

### 3. Leer exámenes como ojos humanos: separación de tinta y primeros planos
- **Separación por histéresis e Inpainting**: Separa tinta roja/verde/púrpura/azul de corrección filtrando traspasos del papel y objetos en los bordes. Genera una **hoja limpia del alumno** y una **hoja de correcciones** numerada (`R1, R2...`) para inspección paralela, conservando también marcas visibles aún no asignadas.
- **Primeros planos por marca y tablas Cloze inclinadas**: Recorta cada marca para verificar visto, cruz o letra escrita, y alinea filas inclinadas de tablas Cloze por número impreso y columnas.
- **Mejoras reales medidas**:

| Evaluación | Enfoque ingenuo | Answer Autopilot | Mejora |
|---|---|---|---|
| **Corrección de exámenes** (37 huecos etiquetados) | Imagen directa al VLM: 21/37 aciertos, 5 falsos errores | Separación + IDs + primeros planos: **32/37 aciertos, 0–1 falso error** | **56% → 86%+** precisión |
| **Gramática con escritura manual** (72 huecos) | Solo OCR: 76% (solo borrado manual: 64%) | OCR + borrado manual + tabla de contexto U2 + continuidad de página | **76% → 97%** (70/72) |
| **Eficiencia de Prompt Cache** (replanificación) | Mensaje nuevo primero (solo caché de sistema) | Catálogo estable primero, consulta al final; precalentamiento de 3 votos | **89%** tasa de aciertos |

- **Nunca culpar al estudiante si el ojo humano puede leerlo**: Ante un hueco ilegible, primero hace un primer plano con visión; solo pide otra foto cuando el texto impreso es físicamente ilegible.

### 4. Flujo multimodelo y motor de Skills curriculares
- **Guardián local (Ollama, p. ej. `qwen3.5:9b`)**: Clasifica 9 intenciones en ~1,5 s con esquemas JSON estrictos. Nunca responde "Recibido" a simples agradecimientos y cede el paso cuando un profesor responde manualmente.
- **Planificación y enseñanza con DeepSeek**: Enruta comprensión lectora, 7-de-5, cloze, gramática, escritura de continuación, redacción práctica y comprensión auditiva a Skills específicos ([rockpunkgod/ANSWER](https://github.com/rockpunkgod/ANSWER)), manteniendo conversaciones continuas de 24 horas por estudiante.
- **Consultas por lotes y recuperación de redacciones omitidas**: Planifica lotes multipágina completos y detecta automáticamente redacciones manuscritas adjuntas aunque el alumno olvidara mencionarlas.

### 5. Búsqueda escalonada, banco local FTS5 y verificación antialucinaciones
- **Evidencia en 4 niveles**: Banco local SQLite FTS5 → búsqueda por imagen (con sondas contra degradación silenciosa) → separación de anotaciones y lectura de columnas con OCR local → texto en capas.
- **Bucle de verificación**: Comprobación de opciones contra la foto original, verificación de género en redacción práctica, revisión semántica ciega con opciones barajadas y **veredicto por mayoría de 3 votos** (`deepseek-v4-pro`) ante conflictos con la corrección del profesor o clave oficial.

### 6. Entrega humanizada e interrupción fluida al completar materiales
- **Ritmo natural**: Espera a que el alumno termine de enviar, confirma recepción y entrega la explicación párrafo por párrafo conservando saltos de línea en ensayos modelo y ocultando el resumen interno.
- **Tono humano (`humanize`)**: Reescribe cualquier mención a "OCR", "programa" o "borrado manual" en un tono docente natural.
- **Reanudación inteligente**: Si el estudiante envía el material faltante a mitad del envío, pausa entre párrafos, fusiona los datos nuevos y continúa sin repetir lo ya enviado.

### 7. Backend nativo puro en Rust, panel web sin dependencias y control remoto móvil
- **Backend oficial en Rust nativo puro (Edition 2024)**: `rust/` incluye más de 260 archivos y el motor `answer-vision` (`rusqlite`, `windows-sys`, `tiny_http`, RapidOCR ONNX). El antiguo backend en Python fue retirado por completo para lograr menor memoria y máxima estabilidad.
- **Panel web sin dependencias**: HTML/CSS/JS puro con diagrama de flujo de 9 pasos en vivo, tabla de tareas del planificador, monitor de saldo/tokens 24h (con extensión Chrome/Edge) e intervención manual por ticket.
- **Control remoto móvil por LAN (PWA)**: Emparejamiento en la misma Wi-Fi con código de 6 dígitos (cookies HttpOnly con hash y bloqueo de rutas sensibles) para ver WeCom en vivo y tomar el control táctil remoto con devolución automática.

### 8. Operaciones desatendidas e ingeniería AI-Native
- **Guardianes de autorrecuperación, correo anonimizado y archivo Git**: Reinicio automático ante pérdida de latido (10 min), vigilancia de Ollama y búsqueda cada 30 s, alertas por correo sin datos personales y archivado automático en Git.
- **Regresión en 6 dominios, verificación L1–L4 y puerta de privacidad**: Suites de integración Rust sin coste de API (`rust/tests/regression_*.rs`), `cargo aa verify` con escaneo de secretos/privacidad, pruebas de UI en Node, informe [`TEST_REPORT.md`](TEST_REPORT.md) y GitHub Actions CI.
- **Benchmarks, KPIs de solo lectura y rollback seguro**: Comparación P50/P95 (`cargo aa bench`), motor de 4 KPIs de solo lectura (`cargo aa metrics`), análisis de impacto (`cargo aa impact`) y actualización/rollback automático (`cargo aa ops`).

---

## Inicio rápido

### Requisitos
- **Sistema**: Windows 10 / 11 con WeCom Desktop iniciado
- **Compilación**: Toolchain estable Rust Edition 2024, x64 MSVC y dependencias nativas de OCR (ver [Guía de visión nativa](rust/research/vision.md)); Node.js para las pruebas de la interfaz.
- **Credenciales**: API Key de DeepSeek (obligatoria); U2-Flash, Ollama local (`qwen3.5:9b`) y búsqueda local son opcionales y configurables desde el panel web.

```powershell
git clone https://github.com/rockpunkgod/answer-agent.git
cd answer-agent/rust

$visionDependencyRoot = 'C:/path/to/native-dependencies'
. ./vision/use-windows-deps.ps1 -DependencyRoot $visionDependencyRoot

cargo build --locked --release --features native-ocr
cargo test --locked --release --features native-ocr --lib --bins --tests
```

Verificación escalonada sin coste de API y ensayo de despliegue:

```powershell
cargo aa verify --tier L1
cargo aa verify --tier L2
cargo aa ops rehearsal
```

Ejecuta `AnswerAutopilot.exe service` y abre `http://127.0.0.1:8770/`. Consulta [`AGENTS.md`](AGENTS.md), [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) y [`docs/OPERATIONS.md`](docs/OPERATIONS.md).

---

## Licencia

Distribuido bajo la [Licencia MIT](LICENSE). Copyright (c) 2026 **rockpunkgod**.

---

<div align="center">

**¿Te resultó inspiradora esta arquitectura desatendida, la visión por separación de tinta o la ingeniería en Rust nativo puro?**

**¡Apoya el proyecto con una ⭐ Star — Issues y PRs son bienvenidos!**

</div>
