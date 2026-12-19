//! Hilfe-Tab: durchsuchbare FAQ (EN/DE), Neustart der Willkommens-Tour, Links.

use crate::ui::ArgusApp;
use crate::ui::i18n::{active_slot, t};
use eframe::egui::{self, Color32, RichText};

/// Eine Frage mit Antwort, jeweils (Englisch, Deutsch).
struct Faq {
    q: (&'static str, &'static str),
    a: (&'static str, &'static str),
}

struct FaqSection {
    title: (&'static str, &'static str),
    items: &'static [Faq],
}

const FAQ: &[FaqSection] = &[
    FaqSection {
        title: ("Getting started", "Erste Schritte"),
        items: &[
            Faq {
                q: ("What is Argus?", "Was ist Argus?"),
                a: (
                    "Argus is a multi-star autoguider. Instead of following a single guide star with a centroid algorithm, it measures up to 20 or more stars at once with small neural networks (Stage 1), fuses them into one robust position (Stage 2, Hive), and predicts mount behaviour over time (Stage 3, Corrector + PPEC). Everything runs locally on your CPU.",
                    "Argus ist ein Mehrstern-Autoguider. Statt einen einzelnen Leitstern mit einem Schwerpunkt-Algorithmus zu verfolgen, vermisst Argus 20 und mehr Sterne gleichzeitig mit kleinen neuronalen Netzen (Stufe 1), verschmilzt sie zu einer robusten Position (Stufe 2, Hive) und sagt das Verhalten der Montierung über die Zeit voraus (Stufe 3, Korrektor + PPEC). Alles läuft lokal auf deiner CPU.",
                ),
            },
            Faq {
                q: ("What are the first steps after installing?", "Was sind die ersten Schritte nach der Installation?"),
                a: (
                    "1. Click Cloud at the top and download the models (V4.6 Pro is recommended).\n2. Open the Hardware tab, connect guide camera and mount, and enter focal length and pixel size.\n3. Press Start Loop in the sidebar and focus until stars look sharp.\n4. Run the Wizard tab once to calibrate.\n5. Press Start Guiding.",
                    "1. Oben auf Cloud klicken und die Modelle laden (empfohlen: V4.6 Pro).\n2. Im Tab Hardware Guide-Kamera und Montierung verbinden und Brennweite sowie Pixelgröße eintragen.\n3. In der Seitenleiste Loop starten und fokussieren, bis die Sterne scharf sind.\n4. Einmal den Tab Assistent zur Kalibrierung durchlaufen.\n5. Guiding starten.",
                ),
            },
            Faq {
                q: ("What equipment do I need?", "Welche Ausrüstung brauche ich?"),
                a: (
                    "A guide camera (on a guide scope or an off-axis guider) and a mount that accepts guide pulses, either via ASCOM, ASCOM Alpaca or INDI, or via the ST-4 port of the guide camera.",
                    "Eine Guide-Kamera (an einem Leitrohr oder einem Off-Axis-Guider) und eine Montierung, die Guide-Impulse annimmt, entweder über ASCOM, ASCOM Alpaca oder INDI oder über den ST-4-Anschluss der Guide-Kamera.",
                ),
            },
            Faq {
                q: ("Can I see the welcome tour again?", "Kann ich die Willkommens-Tour noch einmal sehen?"),
                a: (
                    "Yes, use the button 'Restart welcome tour' at the top of this Help tab.",
                    "Ja, über den Button „Willkommens-Tour neu starten“ oben in diesem Hilfe-Tab.",
                ),
            },
            Faq {
                q: ("How do I update Argus?", "Wie aktualisiere ich Argus?"),
                a: (
                    "Open the Cloud tab and click 'Check for updates'. On Windows Argus can download and install a new version itself: every update is signed, and Argus checks the signature, version and SHA-256 before it replaces anything. Only argus.exe is replaced, your settings, models, darks, logs and training data stay. Argus never checks or installs on its own unless you enable the startup check, and it never installs without your click. On Linux use 'sudo apt upgrade argus', on macOS download the new .dmg.",
                    "Cloud-Tab öffnen und „Nach Updates suchen“ klicken. Unter Windows kann Argus eine neue Version selbst laden und installieren: Jedes Update ist signiert, und Argus prüft Signatur, Version und SHA-256, bevor etwas ersetzt wird. Ersetzt wird nur argus.exe, Einstellungen, Modelle, Darks, Logs und Trainingsdaten bleiben. Argus sucht nur von selbst, wenn du die Prüfung beim Start einschaltest, und installiert nie ohne deinen Klick. Unter Linux „sudo apt upgrade argus“, unter macOS die neue .dmg laden.",
                ),
            },
        ],
    },
    FaqSection {
        title: ("AI models & Cloud", "KI-Modelle & Cloud"),
        items: &[
            Faq {
                q: ("Which model should I use?", "Welches Modell soll ich verwenden?"),
                a: (
                    "Pro: the best choice for most PCs (about 21 ms for 20 stars).\nFlash: faster, for high guide rates or weaker CPUs (about 12 ms).\nFlash Lite: for mini PCs, Intel N100 and Raspberry Pi (about 8 ms).\nUltra: maximum precision for fast desktop CPUs (about 56 ms).\nThe Performance tab shows how fast each model runs on your machine and where the time per frame goes.",
                    "Pro: die beste Wahl für die meisten PCs (etwa 21 ms für 20 Sterne).\nFlash: schneller, für hohe Guide-Raten oder schwächere CPUs (etwa 12 ms).\nFlash Lite: für Mini-PCs, Intel N100 und Raspberry Pi (etwa 8 ms).\nUltra: maximale Präzision für schnelle Desktop-CPUs (etwa 56 ms).\nDer Tab Performance zeigt, wie schnell jedes Modell auf deinem Rechner läuft und wohin die Zeit pro Bild geht.",
                ),
            },
            Faq {
                q: ("What is new in V4.6?", "Was ist neu in V4.6?"),
                a: (
                    "V4.6 was trained on a far more realistic sky simulation: physical atmospheric turbulence for apertures from 30 mm to 20 inch, colour cameras with Bayer pattern, wind and mount vibration during the exposure, long exposures and uncalibrated frames. It is about 10 to 12 percent more accurate than V4.5 overall, and up to 25 percent better with colour cameras and bright stars. Its uncertainty estimate is now honest, so the swarm fusion weights every star correctly.",
                    "V4.6 wurde mit einer deutlich realistischeren Himmelssimulation trainiert: physikalische Luftturbulenz für Öffnungen von 30 mm bis 20 Zoll, Farbkameras mit Bayer-Muster, Wind und Montierungsvibration während der Belichtung, lange Belichtungen und unkalibrierte Bilder. Insgesamt ist V4.6 etwa 10 bis 12 Prozent genauer als V4.5, bei Farbkameras und hellen Sternen bis zu 25 Prozent. Die Unsicherheitsschätzung ist jetzt ehrlich, dadurch gewichtet die Schwarm-Fusion jeden Stern richtig.",
                ),
            },
            Faq {
                q: ("Does Argus go online by itself?", "Geht Argus von selbst online?"),
                a: (
                    "No. Argus only contacts models.argusguiding.com after you click 'Check now' or a download button in the Cloud tab. If you want, you can enable an automatic check at startup there; it is off by default. Hardware discovery only searches your own computer and local network.",
                    "Nein. Argus kontaktiert models.argusguiding.com erst, wenn du im Cloud-Tab auf „Jetzt prüfen“ oder einen Download-Button klickst. Wenn du möchtest, kannst du dort eine automatische Prüfung beim Start einschalten; sie ist standardmäßig aus. Die Hardware-Suche durchsucht nur deinen eigenen Rechner und dein lokales Netzwerk.",
                ),
            },
            Faq {
                q: ("Is any of my data uploaded?", "Werden Daten von mir hochgeladen?"),
                a: (
                    "Only if you opt in. Both ways of sharing data are off by default and nothing is sent until you click upload.\nAnonymous samples (Cloud tab): small 32x32 pixel crops around guide stars plus seeing and signal values, without sky coordinates.\nTraining data mode (for clear nights): every star crop with full annotation, including the sky position of the mount (RA/Dec, hour angle, pier side), exposure, optics and sensor values. The exact list is shown in the training data window before you start.\nNever included: your location, serial numbers, user or computer names, file paths.",
                    "Nur wenn du zustimmst. Beide Wege, Daten zu teilen, sind standardmäßig aus, und gesendet wird erst, wenn du auf Hochladen klickst.\nAnonyme Proben (Cloud-Tab): kleine 32x32-Pixel-Ausschnitte um Leitsterne sowie Seeing- und Signalwerte, ohne Himmelskoordinaten.\nTrainingsdaten-Modus (für klare Nächte): jeder Stern-Ausschnitt mit vollständiger Annotation, einschließlich der Himmelsposition der Montierung (RA/Dec, Stundenwinkel, Pier-Seite), Belichtung, Optik und Sensorwerten. Die genaue Liste steht vor dem Start im Fenster für Trainingsdaten.\nNie enthalten: dein Standort, Seriennummern, Benutzer- oder Rechnernamen, Dateipfade.",
                ),
            },
            Faq {
                q: ("I have V4.6 installed, why does Argus still use V4.5?", "V4.6 ist installiert, warum nutzt Argus noch V4.5?"),
                a: (
                    "Argus switches from V4.5 to the V4.6 model of the same size automatically, unless you selected V4.5 by hand in the AI & Engine tab. In that case your choice is kept. Pick the V4.6 model there to switch back.",
                    "Argus wechselt automatisch von V4.5 auf das V4.6-Modell gleicher Größe, außer du hast V4.5 im Tab KI & Engine von Hand gewählt. Dann bleibt deine Wahl erhalten. Wähle dort das V4.6-Modell, um zurückzuwechseln.",
                ),
            },
            Faq {
                q: ("Can I install models without internet?", "Kann ich Modelle ohne Internet installieren?"),
                a: (
                    "Yes. Copy the .onnx file together with its .json file into the models folder of your Argus data directory (see 'Where does Argus store its files?') and restart Argus.",
                    "Ja. Kopiere die .onnx-Datei zusammen mit der zugehörigen .json-Datei in den Ordner models deines Argus-Datenverzeichnisses (siehe „Wo speichert Argus seine Dateien?“) und starte Argus neu.",
                ),
            },
        ],
    },
    FaqSection {
        title: ("Hardware", "Hardware"),
        items: &[
            Faq {
                q: ("Which cameras are supported?", "Welche Kameras werden unterstützt?"),
                a: (
                    "Natively via the vendor SDK: ZWO ASI, QHY, Player One, ToupTek-based cameras (Omegon, Altair, Ogma) and SVBONY, plus Starlight Xpress directly over USB and Moravian (Windows). Any other camera works via ASCOM (Windows), ASCOM Alpaca or INDI.",
                    "Direkt über das Hersteller-SDK: ZWO ASI, QHY, Player One, Kameras auf ToupTek-Basis (Omegon, Altair, Ogma) und SVBONY, dazu Starlight Xpress direkt über USB und Moravian (Windows). Jede andere Kamera funktioniert über ASCOM (Windows), ASCOM Alpaca oder INDI.",
                ),
            },
            Faq {
                q: ("My camera is not found. What can I do?", "Meine Kamera wird nicht gefunden. Was tun?"),
                a: (
                    "Check that the vendor driver is installed and the camera is plugged in directly (avoid weak USB hubs). Close other programs that may hold the camera, since only one program can use it at a time. For ASCOM Alpaca, make sure the Alpaca server is running. Then click 'Scan All Drivers & Network' in the Hardware tab.",
                    "Prüfe, ob der Herstellertreiber installiert und die Kamera direkt angeschlossen ist (schwache USB-Hubs meiden). Schließe andere Programme, die die Kamera belegen könnten, denn nur ein Programm kann sie gleichzeitig nutzen. Bei ASCOM Alpaca muss der Alpaca-Server laufen. Danach im Tab Hardware auf „Alle Treiber & Netzwerk scannen“ klicken.",
                ),
            },
            Faq {
                q: ("How do I connect my mount?", "Wie verbinde ich meine Montierung?"),
                a: (
                    "In the Hardware tab choose ASCOM (Windows), ASCOM Alpaca or INDI and select your mount. If your mount has no computer connection, connect an ST-4 cable from the guide camera to the mount and choose 'On-Camera ST-4'.",
                    "Im Tab Hardware ASCOM (Windows), ASCOM Alpaca oder INDI wählen und die Montierung auswählen. Hat die Montierung keine Computerverbindung, ein ST-4-Kabel von der Guide-Kamera zur Montierung stecken und „On-Camera ST-4“ wählen.",
                ),
            },
            Faq {
                q: ("Can I use a colour (OSC) guide camera?", "Kann ich eine Farbkamera (OSC) als Guide-Kamera nutzen?"),
                a: (
                    "Yes. At binning 1x1 Argus automatically smooths the Bayer pattern into a clean luminance image before measuring stars. With 2x2 binning the camera already combines the colour pixels.",
                    "Ja. Bei Binning 1x1 glättet Argus das Bayer-Muster automatisch zu einem sauberen Luminanzbild, bevor die Sterne vermessen werden. Bei 2x2-Binning fasst die Kamera die Farbpixel bereits selbst zusammen.",
                ),
            },
            Faq {
                q: ("I use an off-axis guider with a rotator.", "Ich nutze einen Off-Axis-Guider mit Rotator."),
                a: (
                    "Enable 'OAG Mode' under Rotator & OAG Calibration Sync in the Hardware tab and connect the rotator. Argus then rotates the calibration live with the rotator angle, so you do not need to recalibrate after rotating.",
                    "Im Tab Hardware unter Rotator & OAG-Kalibrierungs-Sync den OAG-Modus aktivieren und den Rotator verbinden. Argus dreht die Kalibrierung dann live mit dem Rotatorwinkel mit, ein Neukalibrieren nach dem Drehen ist nicht nötig.",
                ),
            },
        ],
    },
    FaqSection {
        title: ("Calibration & guiding", "Kalibrierung & Guiding"),
        items: &[
            Faq {
                q: ("How do I calibrate?", "Wie kalibriere ich?"),
                a: (
                    "Start the loop, then open the Wizard tab. It runs four phases: sensor and hot pixels, seeing, mount axes and periodic error. Point the telescope near the meridian and the celestial equator for best results. You only need to repeat it when you change the guide camera, its orientation or the guide scope.",
                    "Loop starten, dann den Tab Assistent öffnen. Er durchläuft vier Phasen: Sensor und Hotpixel, Seeing, Montierungsachsen und periodischer Fehler. Für das beste Ergebnis das Teleskop nahe Meridian und Himmelsäquator ausrichten. Wiederholen musst du das nur, wenn du Guide-Kamera, deren Ausrichtung oder das Leitrohr änderst.",
                ),
            },
            Faq {
                q: ("Do I need to recalibrate after a meridian flip?", "Muss ich nach einem Meridian-Flip neu kalibrieren?"),
                a: (
                    "No. Argus reads the pier side from the mount and flips the calibration automatically.",
                    "Nein. Argus liest die Pier-Seite von der Montierung und spiegelt die Kalibrierung automatisch.",
                ),
            },
            Faq {
                q: ("Does Argus keep the calibration between sessions?", "Behält Argus die Kalibrierung zwischen Sitzungen?"),
                a: (
                    "Argus saves every calibration to calibration.toml in the folder of the active equipment profile and compares the next one with it. Below the Wizard you can enable 'Restore the last calibration at startup'; Argus then uses it as long as focal length, pixel size and binning are unchanged. After each calibration Argus checks the result like PHD2 does: too little star motion, axes not perpendicular, RA and DEC rates that do not fit the declination, and large changes against the last calibration. Findings appear in the sidebar.",
                    "Argus speichert jede Kalibrierung in calibration.toml im Ordner des aktiven Ausrüstungsprofils und vergleicht die nächste damit. Unter dem Assistenten lässt sich „Letzte Kalibrierung beim Start wiederherstellen“ einschalten; Argus nutzt sie dann, solange Brennweite, Pixelgröße und Binning gleich sind. Nach jeder Kalibrierung prüft Argus das Ergebnis wie PHD2: zu wenig Sternbewegung, nicht rechtwinklige Achsen, RA- und DEC-Raten, die nicht zur Deklination passen, und große Änderungen gegenüber der letzten Kalibrierung. Befunde erscheinen in der Seitenleiste.",
                ),
            },
            Faq {
                q: ("What does the Guiding Assistant do?", "Was macht der Guiding Assistant?"),
                a: (
                    "It sits below the Wizard and works like the one in PHD2. While guiding, it pauses the guide pulses for one to a few minutes and measures how the star moves on its own: seeing per frame, DEC drift with the polar alignment error, RA periodic error and the averaging time at which the scatter is smallest. It then recommends a min-move and a DEC direction mode and applies them on request.",
                    "Er liegt unter dem Assistenten und arbeitet wie der in PHD2. Während des Guidings pausiert er die Guide-Pulse für eine bis einige Minuten und misst, wie sich der Stern von selbst bewegt: Seeing pro Bild, DEC-Drift mit dem Polfehler, den periodischen Fehler in RA und die Mittelungszeit, bei der die Streuung am kleinsten ist. Danach empfiehlt er Min-Move und DEC-Richtungsmodus und übernimmt sie auf Wunsch.",
                ),
            },
            Faq {
                q: (
                    "How do I polar align with Argus?",
                    "Wie richte ich mit Argus auf den Pol aus?",
                ),
                a: (
                    "With the drift method below the Guiding Assistant in the Calibration tab. It needs no view of the pole and no plate solving. While guiding, Argus pauses only the DEC pulses and measures how fast the star drifts in declination. Near the meridian that shows the azimuth error, about 3 hours east or west the altitude error; two positions give both, with direction and amount for each knob. After turning the knobs, clear the measurements and measure again. Tools with plate solving (N.I.N.A., SharpCap) are faster and show the change live; the drift method works with any guide camera.",
                    "Mit der Drift-Methode unter dem Guiding-Assistenten im Tab Kalibrierung. Sie braucht weder Sicht auf den Pol noch Plate-Solving. Während des Guidings pausiert Argus nur die DEC-Pulse und misst, wie schnell der Stern in Deklination wegläuft. Nahe dem Meridian zeigt das den Azimutfehler, etwa 3 Stunden östlich oder westlich den Höhenfehler; zwei Positionen ergeben beide, mit Richtung und Betrag für jede Schraube. Nach dem Drehen die Messungen löschen und neu messen. Werkzeuge mit Plate-Solving (N.I.N.A., SharpCap) sind schneller und zeigen die Änderung live; die Drift-Methode funktioniert mit jeder Guide-Kamera.",
                ),
            },
            Faq {
                q: (
                    "Argus asks about a crash report at startup. What is sent?",
                    "Argus fragt beim Start nach einem Absturzbericht. Was wird gesendet?",
                ),
                a: (
                    "Argus notes when it starts and removes the note when it closes normally. If the note is still there at the next start, the last session ended without a normal exit (crash, frozen driver, power cut, ended in the task manager), and Argus offers to send a short report: Argus version, operating system, the error report if there is one, and the end of the session log. User name, computer name, home folder and IP addresses are removed first; click \"Show exactly what is sent\" to read it. Nothing is sent unless you click Send. The full logs stay in the logs folder.",
                    "Argus vermerkt beim Start, dass es läuft, und entfernt den Vermerk beim normalen Beenden. Ist er beim nächsten Start noch da, endete die letzte Sitzung ohne normales Beenden (Absturz, hängender Treiber, Stromausfall, im Task-Manager beendet), und Argus bietet an, einen kurzen Bericht zu senden: Argus-Version, Betriebssystem, den Fehlerbericht, falls vorhanden, und das Ende des Session-Logs. Benutzername, Rechnername, Benutzerordner und IP-Adressen werden vorher entfernt; mit \"Genau anzeigen, was gesendet wird\" lässt sich alles lesen. Gesendet wird nur, wenn du auf Senden klickst. Die vollständigen Logs bleiben im Ordner logs.",
                ),
            },
            Faq {
                q: (
                    "Does Argus remember my mount's periodic error and backlash?",
                    "Merkt sich Argus den periodischen Fehler und das Spiel meiner Montierung?",
                ),
                a: (
                    "Yes, with the option \"Automatic profile per mount\" in the AI Engine tab (off by default). Argus then stores the learned PE curve and the DEC backlash per mount and loads them when the mount connects. Because most mounts lose their worm position when switched off, Argus does not store the phase: at guiding start it only searches where in the period the worm currently is, which usually takes 15 to 45 seconds. The mount is recognised by driver type and device name, since ASCOM, Alpaca and INDI report no serial number.",
                    "Ja, mit der Option \"Automatisches Profil je Montierung\" im AI-Engine-Tab (Standard aus). Argus speichert dann die gelernte PE-Kurve und das DEC-Spiel pro Montierung und lädt sie beim Verbinden. Weil die meisten Montierungen beim Ausschalten ihre Schneckenposition verlieren, speichert Argus die Phase nicht: Beim Guiding-Start sucht es nur, wo in der Periode die Schnecke gerade steht, meist in 15 bis 45 Sekunden. Erkannt wird die Montierung an Treiberart und Gerätename, weil ASCOM, Alpaca und INDI keine Seriennummer melden.",
                ),
            },
            Faq {
                q: ("What are the advanced guiding options?", "Was sind die erweiterten Guiding-Optionen?"),
                a: (
                    "In the sidebar under 'Advanced guiding'. The defaults are the previous Argus behaviour.\nDEC direction decision: Argus (Kalman with hysteresis), Resist Switch (like PHD2, switches only when several frames agree) or Sequential (statistical test, fewest direction changes).\nBacklash compensation: fixed share of the measured backlash, or Adaptive, which learns the backlash from the star motion after each DEC reversal and lowers it when the kick overshoots.\nReject outlier frames: skips a frame that does not fit the prediction (satellite, gust of wind).\nMax RA and DEC pulse, and a separate DEC guide rate (0 = same as RA). When pulses keep hitting the maximum, Argus warns in the status line.",
                    "In der Seitenleiste unter „Erweitertes Guiding“. Standard ist das bisherige Argus-Verhalten.\nDEC-Richtungsentscheid: Argus (Kalman mit Hysterese), Resist Switch (wie PHD2, wechselt erst, wenn mehrere Bilder übereinstimmen) oder Sequenziell (statistischer Test, die wenigsten Richtungswechsel).\nSpiel-Kompensation: fester Anteil des gemessenen Spiels oder Lernend, das das Spiel aus der Sternbewegung nach jedem DEC-Wechsel lernt und senkt, wenn der Kick überschießt.\nAusreißer-Bilder verwerfen: überspringt ein Bild, das nicht zur Vorhersage passt (Satellit, Windstoß).\nMax. RA- und DEC-Puls sowie eine eigene DEC-Guide-Rate (0 = wie RA). Liegen Pulse wiederholt am Maximum, warnt Argus in der Statuszeile.",
                ),
            },
            Faq {
                q: ("Which exposure time should I use?", "Welche Belichtungszeit soll ich verwenden?"),
                a: (
                    "Usually 1 to 2 seconds. Shorter exposures follow seeing too much, longer ones react slowly to wind. Auto-Exposure in the sidebar picks a time automatically and snaps it to your dark library.",
                    "Meist 1 bis 2 Sekunden. Kürzere Belichtungen folgen zu sehr dem Seeing, längere reagieren träge auf Wind. Die Belichtungsautomatik in der Seitenleiste wählt die Zeit automatisch und rastet sie auf deine Dark-Bibliothek ein.",
                ),
            },
            Faq {
                q: ("Do I need dark frames?", "Brauche ich Dark-Frames?"),
                a: (
                    "Recommended, but not required. Build a dark library in the Hardware tab with the lens cap on; Argus then removes hot pixels and amp glow. V4.6 also handles uncalibrated frames well.",
                    "Empfohlen, aber nicht nötig. Im Tab Hardware mit aufgesetzter Kappe eine Dark-Bibliothek erstellen; Argus entfernt dann Hotpixel und Verstärkerglühen. V4.6 kommt aber auch mit unkalibrierten Bildern gut zurecht.",
                ),
            },
            Faq {
                q: ("What does PPEC do?", "Was macht PPEC?"),
                a: (
                    "Predictive periodic error correction. Argus learns the periodic error of your mount's worm gear and corrects it before it shows up in the guide star. After a slew it finds the worm phase again within about 15 to 30 seconds.",
                    "Vorausschauende Korrektur des periodischen Fehlers. Argus lernt den periodischen Fehler der Schnecke deiner Montierung und korrigiert ihn, bevor er im Leitstern sichtbar wird. Nach einem Schwenk findet Argus die Schneckenphase in etwa 15 bis 30 Sekunden wieder.",
                ),
            },
            Faq {
                q: ("What happens when clouds pass?", "Was passiert, wenn Wolken durchziehen?"),
                a: (
                    "With cloud coasting enabled, Argus keeps correcting the known drift and periodic error blindly while all stars are hidden, and locks back on when they return. The eye turns amber during that time.",
                    "Mit aktivierter Wolken-Überbrückung korrigiert Argus die bekannte Drift und den periodischen Fehler blind weiter, solange alle Sterne verdeckt sind, und rastet wieder ein, sobald sie zurück sind. Das Auge wird in dieser Zeit bernsteinfarben.",
                ),
            },
            Faq {
                q: ("Can Argus guide on a comet?", "Kann Argus auf einen Kometen guiden?"),
                a: (
                    "Yes. Click on the comet and use 'Comet Vector & Main Scope' in the star inspector: Argus measures the comet's motion against the star field and then shifts the lock position at exactly that rate.",
                    "Ja. Klicke auf den Kometen und nutze „Kometen-Vektor & Hauptoptik“ im Stern-Inspektor: Argus misst die Bewegung des Kometen gegenüber dem Sternfeld und verschiebt die Lock-Position danach genau mit dieser Rate.",
                ),
            },
        ],
    },
    FaqSection {
        title: ("N.I.N.A. & other software", "N.I.N.A. & andere Software"),
        items: &[
            Faq {
                q: ("How do I use Argus with N.I.N.A.?", "Wie nutze ich Argus mit N.I.N.A.?"),
                a: (
                    "Argus speaks the PHD2 protocol. In N.I.N.A. select 'PHD2' as guider with host localhost and port 4400, then connect while Argus is running. Dithering, settling and guiding start and stop work as with PHD2.",
                    "Argus spricht das PHD2-Protokoll. In N.I.N.A. als Guider „PHD2“ mit Host localhost und Port 4400 wählen und verbinden, während Argus läuft. Dithering, Settling sowie Start und Stopp des Guidings funktionieren wie mit PHD2.",
                ),
            },
            Faq {
                q: ("Can I analyse my guiding in PHD2 Log Viewer?", "Kann ich mein Guiding im PHD2 Log Viewer auswerten?"),
                a: (
                    "Yes. Argus writes PHD2-compatible guide logs to logs/PHD2_GuideLog_*.txt in its data directory.",
                    "Ja. Argus schreibt PHD2-kompatible Guide-Logs nach logs/PHD2_GuideLog_*.txt in seinem Datenverzeichnis.",
                ),
            },
        ],
    },
    FaqSection {
        title: ("Troubleshooting", "Fehlersuche"),
        items: &[
            Faq {
                q: ("The eye turned red. What does that mean?", "Das Auge ist rot. Was bedeutet das?"),
                a: (
                    "Something needs your attention, for example a lost connection or a missing model. Read the status line next to the tabs, then click the eye to dismiss the warning.",
                    "Etwas braucht deine Aufmerksamkeit, zum Beispiel eine verlorene Verbindung oder ein fehlendes Modell. Lies die Statuszeile neben den Tabs und klicke dann aufs Auge, um die Warnung zurückzusetzen.",
                ),
            },
            Faq {
                q: ("Argus keeps losing the stars.", "Argus verliert ständig die Sterne."),
                a: (
                    "Check focus first. Then try a longer exposure or a higher gain, and make sure no dew is forming on the optics. When a star-lost error happens, Argus saves a diagnostic FITS image to the logs folder that helps with analysis.",
                    "Prüfe zuerst den Fokus. Dann eine längere Belichtung oder einen höheren Gain probieren und sicherstellen, dass sich kein Tau auf der Optik bildet. Bei einem Sternverlust speichert Argus ein Diagnose-FITS im Ordner logs, das bei der Analyse hilft.",
                ),
            },
            Faq {
                q: ("Guiding oscillates or overshoots.", "Das Guiding schwingt oder überkorrigiert."),
                a: (
                    "Repeat the calibration first, since a wrong guide rate is the most common cause. If DEC jumps back and forth, set the DEC backlash or restrict DEC to one direction in the Controller section of the sidebar. Wind and an unbalanced mount also cause this.",
                    "Wiederhole zuerst die Kalibrierung, denn eine falsche Guide-Rate ist die häufigste Ursache. Springt DEC hin und her, im Bereich Regler der Seitenleiste das DEC-Getriebespiel einstellen oder DEC auf eine Richtung beschränken. Auch Wind und eine schlecht ausbalancierte Montierung führen dazu.",
                ),
            },
            Faq {
                q: ("Argus uses a lot of CPU.", "Argus braucht viel CPU."),
                a: (
                    "Choose a smaller model (Flash or Flash Lite) or fewer stars in the AI & Engine tab. The Performance tab shows the time per frame, split into readout, AI stages, control and display.",
                    "Wähle im Tab KI & Engine ein kleineres Modell (Flash oder Flash Lite) oder weniger Sterne. Der Tab Performance zeigt die Zeit pro Bild, aufgeteilt in Auslesen, KI-Stufen, Regelung und Anzeige.",
                ),
            },
            Faq {
                q: ("Where does Argus store its files?", "Wo speichert Argus seine Dateien?"),
                a: (
                    "Windows: next to argus.exe if that folder is writable, otherwise in %LOCALAPPDATA%\\Argus.\nLinux: ~/.local/share/argus\nmacOS: ~/Library/Application Support/Argus\nInside you find config.toml (settings of the active profile and global settings), profiles (one folder per equipment profile with profile.toml, calibration.toml and the dark library), models (AI models), mounts (mount profiles) and logs (guide logs, session log, diagnostics).",
                    "Windows: neben argus.exe, wenn der Ordner beschreibbar ist, sonst in %LOCALAPPDATA%\\Argus.\nLinux: ~/.local/share/argus\nmacOS: ~/Library/Application Support/Argus\nDarin liegen config.toml (Einstellungen des aktiven Profils und globale Einstellungen), profiles (ein Ordner pro Ausrüstungsprofil mit profile.toml, calibration.toml und der Dark-Bibliothek), models (KI-Modelle), mounts (Montierungsprofile) und logs (Guide-Logs, Sitzungslog, Diagnosen).",
                ),
            },
            Faq {
                q: ("How do equipment profiles work?", "Wie funktionieren Ausrüstungsprofile?"),
                a: (
                    "Under Settings, each profile holds one complete setup: camera, mount, optics, guiding settings, calibration and dark library. Language, theme, AI model and cloud settings apply to all profiles. A new profile is either a copy of the current settings or starts with default values, in both cases without calibration and darks. Switching restarts Argus so that everything is loaded cleanly; stop the loop and guiding first. The active profile is shown in the top bar. On the first start with profiles, Argus creates the profile \"Default\" from your previous settings and moves calibration and darks there.",
                    "Unter Einstellungen enthält jedes Profil ein komplettes Setup: Kamera, Montierung, Optik, Guiding-Einstellungen, Kalibrierung und Dark-Bibliothek. Sprache, Farbschema, KI-Modell und Cloud-Einstellungen gelten für alle Profile. Ein neues Profil ist entweder eine Kopie der aktuellen Einstellungen oder beginnt mit Standardwerten, in beiden Fällen ohne Kalibrierung und Darks. Ein Wechsel startet Argus neu, damit alles sauber geladen wird; vorher Belichtungsschleife und Guiding beenden. Das aktive Profil steht in der Kopfzeile. Beim ersten Start mit Profilen legt Argus aus den bisherigen Einstellungen das Profil \"Default\" an und verschiebt Kalibrierung und Darks dorthin.",
                ),
            },
            Faq {
                q: ("How do I reset all settings?", "Wie setze ich alle Einstellungen zurück?"),
                a: (
                    "Close Argus and delete config.toml and the profiles folder in the data directory. On the next start Argus begins fresh, including the welcome tour. Models, mount profiles and logs are kept. If you delete only config.toml, Argus keeps your equipment profiles and starts with the first one.",
                    "Argus schließen und config.toml sowie den Ordner profiles im Datenverzeichnis löschen. Beim nächsten Start beginnt Argus frisch, inklusive Willkommens-Tour. Modelle, Montierungsprofile und Logs bleiben erhalten. Wer nur config.toml löscht, behält die Ausrüstungsprofile; Argus startet dann mit dem ersten.",
                ),
            },
            Faq {
                q: ("Where can I report a bug?", "Wo kann ich einen Fehler melden?"),
                a: (
                    "On GitHub at github.com/WBGaming/Argus (Issues). Please attach logs/argus_session.log and, if available, the diagnostic FITS from the logs folder.",
                    "Auf GitHub unter github.com/WBGaming/Argus (Issues). Bitte logs/argus_session.log und, falls vorhanden, das Diagnose-FITS aus dem Ordner logs anhängen.",
                ),
            },
        ],
    },
];

impl ArgusApp {
    pub(in crate::ui) fn show_help_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading(t("Help & FAQ", "Hilfe & FAQ"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .button(t("▶ Restart welcome tour", "▶ Willkommens-Tour neu starten"))
                    .clicked()
                {
                    self.restart_welcome_tour();
                }
            });
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(t("🔎 Search:", "🔎 Suche:"));
            ui.add(
                egui::TextEdit::singleline(&mut self.help_query)
                    .hint_text(t("e.g. N.I.N.A., dark, color camera", "z. B. N.I.N.A., Dark, Farbkamera"))
                    .desired_width(320.0),
            );
            if !self.help_query.is_empty() && ui.small_button("✖").clicked() {
                self.help_query.clear();
            }
        });
        ui.horizontal(|ui| {
            ui.hyperlink_to("argusguiding.com", "https://argusguiding.com");
            ui.label("·");
            ui.hyperlink_to(
                t("Report a bug on GitHub", "Fehler auf GitHub melden"),
                "https://github.com/WBGaming/Argus/issues",
            );
            ui.label("·");
            ui.label(
                RichText::new(format!("Argus v{}", env!("CARGO_PKG_VERSION")))
                    .color(Color32::from_rgb(140, 155, 175)),
            );
        });
        ui.separator();

        let query = self.help_query.trim().to_lowercase();
        let lang = active_slot();
        let pick = |p: (&'static str, &'static str)| t(p.0, p.1);
        let mut any_hit = false;

        egui::ScrollArea::vertical()
            .id_salt("help_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (si, section) in FAQ.iter().enumerate() {
                    let hits: Vec<(usize, &Faq)> = section
                        .items
                        .iter()
                        .enumerate()
                        .filter(|(_, f)| {
                            query.is_empty()
                                || pick(f.q).to_lowercase().contains(&query)
                                || pick(f.a).to_lowercase().contains(&query)
                        })
                        .collect();
                    if hits.is_empty() {
                        continue;
                    }
                    any_hit = true;
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(pick(section.title))
                            .size(17.0)
                            .strong()
                            .color(Color32::from_rgb(108, 182, 230)),
                    );
                    ui.add_space(2.0);
                    for (qi, faq) in hits {
                        // Sprache in der ID, damit der Auf/Zu-Zustand beim Umschalten sauber bleibt;
                        // Suchtreffer werden automatisch aufgeklappt
                        let id = ui.make_persistent_id(("help_faq", si, qi, lang, !query.is_empty()));
                        egui::collapsing_header::CollapsingState::load_with_default_open(
                            ui.ctx(),
                            id,
                            !query.is_empty(),
                        )
                        .show_header(ui, |ui| {
                            ui.label(RichText::new(pick(faq.q)).strong());
                        })
                        .body(|ui| {
                            ui.label(
                                RichText::new(pick(faq.a)).color(Color32::from_rgb(196, 208, 222)),
                            );
                            ui.add_space(4.0);
                        });
                    }
                }
                if !any_hit {
                    ui.add_space(12.0);
                    ui.label(t(
                        "No matching question. Try a different word or report it on GitHub.",
                        "Keine passende Frage gefunden. Versuche ein anderes Wort oder melde dich auf GitHub.",
                    ));
                }
            });
    }
}
