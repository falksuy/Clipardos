<p align="center">
  <picture>
    <source media="(prefers-color-scheme: light)" srcset="assets/wordmark-light.png">
    <img src="assets/wordmark.png" alt="Clipardos" width="480">
  </picture>
</p>

Grabador de repetición para Windows desarrollado en Rust, priorizando el menor consumo de recursos sin perder calidad: mantiene los últimos segundos en un búfer y guarda el clip al instante, También permite grabar en disco sin límite de duración.

![Pantalla principal: búfer activo, captura de pantalla y ajustes de audio](assets/inicio.png)

## Por qué

- **Un solo ejecutable.** No instala nada, no necesita nada más, se mueve a cualquier carpeta.
- **Lo hace la placa.** Captura y codifica por hardware, así el juego no pierde FPS.
- **Búfer de verdad.** En memoria o en disco, para tener minutos atrás sin llenar la RAM.
- **Sin ventanas encima.** Vive en la bandeja y se maneja con atajos que funcionan con el juego adelante.
- **Opciones avanzadas.** Codificador, tasa de bits, audio, fotograma clave, prioridad y límite de RAM, para ajustar la grabación a tu gusto.
- **Editor incluido.** Biblioteca, vista previa, recorte, velocidad, audio y exportación por placa.
- **Disponible en 3 idiomas.** español, inglés y portugués; por defecto toma el de Windows.
- **Si se corta la luz, no se pierde la grabacion.** La grabación queda guardada en disco y se termina de reparar sola, en segundo plano, al volver a abrir Clipardos. (Esto no incluye el buffer en RAM)

![Editor de Clipardos: biblioteca y línea de tiempo](assets/editor.png)

## Inicio rápido

1. Abrí `Clipardos.exe`.
2. Dejá el búfer activo y jugá.
3. `Ctrl+Shift+S` guarda los últimos 90 segundos (se puede cambiar desde Atajos).
4. Los clips quedan en `Videos\Clipardos`, en una carpeta con el nombre del juego.

## Atajos

| Acción | Tecla |
|---|---|
| Guardar clip | `Ctrl+Shift+S` |
| Empezar o terminar una grabación | `Ctrl+F7` |
| Pausar o reanudar la grabación | `Ctrl+F9` |
| Terminar la grabación | `Shift+F7` |
| Activar o pausar el búfer | `Ctrl+PageUp` |
| Micrófono | `Ctrl+PageDown` |

Se pueden cambiar desde **Atajos**.

## Requisitos

- Windows 10 u 11 de 64 bits.
- Placa con H.264 por hardware (NVIDIA, AMD o Intel). Sin una, graba igual por software, consumiendo más CPU.

## Datos

- Configuración y registros: `%APPDATA%\Clipardos\rust`.
- Clips: `Videos\Clipardos`.

## Licencia

**GNU General Public License, versión 3 o posterior** (GPL-3.0-or-later): se puede usar, estudiar, copiar y modificar libremente, pero quien lo distribuya (modificado o no) tiene que publicar su código bajo la misma licencia. No se puede cerrar ni vender como producto propietario.

Copyright (c) 2026 Falks. El nombre "Clipardos" y el logo son de su autor.

## Créditos

El editor está hecho con [eframe/egui](https://github.com/emilk/egui), de emilk (MIT/Apache-2.0). En `vendor/eframe` hay una copia de eframe 0.29.1 con un arreglo propio.
