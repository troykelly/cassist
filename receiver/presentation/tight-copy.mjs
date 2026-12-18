// Concise equivalents of the reviewed statuses for a short, enlarged frame.
// Essential recovery actions remain in the frame; no scroll input is assumed.
export const tightCopy = {
  en: {
    ready: ['Ready to play', '', 'Start playback on your device.'],
    buffering: ['Buffering audio', '', 'No action needed.'],
    lost: ['Connection lost', '', 'On the start device, select this display and retry.'],
    access: ['Player unreachable', '', 'Reconnect on the original device and retry.'],
    format: ['Unsupported audio', '', 'Choose another item on the original device.'],
    source: ['Audio unavailable', '', 'Retry or choose another item on the original device.'],
    failed: ['Playback failed', '', 'Retry on the original device.'],
    unknown: ['Playback status unavailable', '', 'Check the device you used to start playback.'],
    unsupported: ['Can’t turn off the backlight', '', 'Showing black keeps it on.'],
    pending: ['Turning off the backlight…', '', 'Waiting for confirmation.'],
    unverified: ['Backlight status unknown', '', 'Check the device you used to change it.'],
    stayedOn: ['Backlight stayed on', '', 'Check the device you used to change it.'],
  },
  de: {
    ready: ['Bereit', '', 'Starte die Wiedergabe auf deinem Gerät.'],
    connecting: ['Verbindet', '', 'Kein Eingriff nötig.'],
    buffering: ['Puffert Audio', '', 'Kein Eingriff nötig.'],
    reconnecting: ['Ton unterbrochen', 'Verbindet erneut.', 'Kein Eingriff nötig.'],
    lost: ['Verbindung verloren', '', 'Am Startgerät Bildschirm neu wählen und erneut starten.'],
    access: ['Player nicht erreichbar', '', 'Am Startgerät neu verbinden und erneut versuchen.'],
    format: ['Audioformat ungeeignet', '', 'Am Startgerät einen anderen Titel wählen.'],
    source: ['Audio fehlt', '', 'Am Startgerät erneut versuchen oder anderen Titel wählen.'],
    failed: ['Wiedergabe fehlgeschlagen', '', 'Am Startgerät erneut versuchen.'],
    unknown: ['Status unbekannt', '', 'Wiedergabe am Startgerät prüfen.'],
    unsupported: ['Licht nicht abschaltbar', '', 'Schwarz lässt das Licht an.'],
    pending: ['Licht wird ausgeschaltet…', '', 'Bestätigung steht aus.'],
    unverified: ['Lichtstatus unklar', '', 'Am Gerät prüfen, das die Einstellung änderte.'],
    stayedOn: ['Licht blieb an', '', 'Am Gerät prüfen, das die Einstellung änderte.'],
    backOn: ['Bildschirm wieder an', '', 'Wiedergabedetails bleiben verborgen.'],
  },
  ar: {
    buffering: ['جارٍ تحميل الصوت', '', 'لا يلزم اتخاذ أي إجراء.'],
    unverified: ['حالة الإضاءة غير معروفة', '', 'تحقق من الجهاز الذي غيّرت الإعداد منه.'],
  },
};
