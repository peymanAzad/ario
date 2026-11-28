# Run with python3 scripts/record_vhs.py for the current theme and isolated clipboard.
# The wrapper exports ario-readme.gif, then removes this intermediate.
Output .demo/ario-readme/recordings/.capture.mp4
Output .demo/ario-readme/recordings/ario.txt
Set Shell bash
Set FontSize 20
Set FontFamily "JetBrainsMono Nerd Font Mono"
Set Width 1440
Set Height 900
Set Framerate 15
Set Theme "Catppuccin Frappe"
Set Padding 16
Set WindowBar Colorful
Set CursorBlink false
Set TypingSpeed 90ms
Set WaitTimeout 60s

Require python3

Hide
Copy "https://download.blender.org/durian/trailer/sintel_trailer-720p.mp4"
Type@1ms "python3 scripts/demo.py ui"
Enter
Wait+Screen /proxy:up/
Wait+Screen /Main Queue/
Type "1"
Down
Sleep 500ms
Type "3"
Down@45ms 24

Show
Sleep 850ms

# Open the clipboard importer first, then start the selected transfer.
Type "v"
Wait+Screen /Import from Clipboard/
Sleep 2s
Screenshot .demo/ario-readme/recordings/clipboard.png
Tab
Sleep 300ms
Right@130ms 2
Down
Right@130ms 2
Sleep 1450ms
Screenshot .demo/ario-readme/recordings/import-options.png
Tab
Type "s"
Hide
Wait+Screen /sintel_trailer-720p\.mp4[^\n]*[0-9]+\.[0-9]+%[^\n]*[0-9]+\.[0-9]+ (KB|MB)\/s/
Type "3"
Down@45ms 24
Show
Sleep 2200ms

# Create a queue and set it to run on weekends.
Type "1n"
Wait+Screen /Create Queue/
Enter
Type@75ms "weekend projects"
Enter
Down
Right
Sleep 1400ms
Screenshot .demo/ario-readme/recordings/create-queue.png
Tab
Right
Down@120ms 2
Right@90ms 5
Space
Right
Space
Sleep 1800ms
Screenshot .demo/ario-readme/recordings/create-schedule.png
Tab
Enter
Type@70ms "echo Downloads complete"
Enter
Down
Enter
Type@75ms "echo Queue stopped"
Enter
Sleep 1800ms
Screenshot .demo/ario-readme/recordings/create-events.png
Hide
Type "s"
Wait+Screen /(^|\n)[^\n]{0,8}weekend projects/

# Show the existing overnight schedule.
Down@140ms 2
Enter
Wait+Screen /Edit Queue: overnight/
Tab
Show
Sleep 1800ms
Screenshot .demo/ario-readme/recordings/schedule.png
Hide
Escape
Up@140ms 2
Wait+Screen /sintel_trailer-720p\.mp4/
Type "3"
Down@45ms 24
Show
Sleep 2300ms

Hide
Ctrl+c
Sleep 1s
