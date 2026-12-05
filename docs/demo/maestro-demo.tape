Output maestro-demo.mp4
Output maestro-demo.gif
Set Shell "bash"
Set FontSize 15
Set Width 1280
Set Height 720
Set Padding 12
Set Theme "Catppuccin Mocha"
Set TypingSpeed 55ms

Hide
Type "export HOME=/tmp/demohome XDG_CONFIG_HOME=/tmp/demohome/.config XDG_STATE_HOME=/tmp/demohome/.state MAESTRO_HOME=/workspace/maestro-rewrite/work PS1='$ ' && cd /tmp/demohome && clear"
Enter
Show

Type "# maestro: orquestador de agentes de codigo (modo --demo: datos de ejemplo, sin agentes reales)"
Enter
Sleep 1.2s
Type "maestro --profile personal --demo"
Enter
Sleep 3.5s

# tabs / project spaces
Ctrl+a
Type "2"
Sleep 2s
Ctrl+a
Type "3"
Sleep 2s
Ctrl+a
Type "1"
Sleep 1.8s

# project picker
Ctrl+a
Type "w"
Sleep 2.2s
Escape
Sleep 1s

# create project dialog
Ctrl+a
Type "c"
Sleep 1.5s
Type "tienda"
Sleep 400ms
Tab
Sleep 300ms
Type "~/code/shop-api"
Sleep 2s
Escape
Sleep 1s

# type a request (cancel without sending)
Type "i"
Sleep 1s
Type "Agregar paginacion al endpoint /orders"
Sleep 2.2s
Escape
Sleep 1s

# zoom the log panel
Ctrl+a
Type "z"
Sleep 2.2s
Ctrl+a
Type "z"
Sleep 1s

# help screen
Type "?"
Sleep 3.5s
Type "?"
Sleep 1s

# quit cleanly via confirmation
Type "q"
Sleep 2s
Type "s"
Sleep 1.5s
