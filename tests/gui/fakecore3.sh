#!/bin/sh
# Third stand-in engine: readable One S, versions not downloaded. The GUI-only check
# supplies a dummy proof; the fake flash command checks the pipe and always refuses.
proof=$(printf '%096d' 1)
old="$XDG_DATA_HOME/CRET_045E_02EA_v_3_1_1221_0_h_jTiIiA-dTfNAZIUbSuoMSX27Ig0xbGGxBRXtY1vHBbg=.bin"
case "$1" in
status)
 echo '{"version":"0.2.0","protocol":2,"devices":[{"bus":1,"address":123,"vid":"045e","pid":"02ea","firmware":"5.23","name":"Xbox One S controller (model 1708)","code":"CRET","level":"verified","readable":true,"driver_missing":false,"downgrade":true,"offers":[{"file":"a","version":"5.23.6","direction":"same","downloaded":false,"corrupt":false},{"file":"b","version":"5.17.1","direction":"downgrade","downloaded":false,"corrupt":false}]}],"usb_error":"","flash_enabled":true,"interrupted":null,"fw_dir":"/tmp/fw"}';;
version)
 [ "$*" = 'version --device 1:123:045e:02ea:5.23 --for-confirmation' ] || exit 2
 sleep 2
 echo '{"ok":true,"version":"5.23.6","code":"CRET","parts":[{"stage":2,"version":"5.23.6"},{"stage":4,"version":"5.23.330"},{"stage":3,"version":"5.23.6"}],"unfinished":false,"restored":true,"bus":1,"address":123,"identity":"'"$proof"'"}';;
manual)
 [ "$*" = "manual $old" ] || exit 2
 echo '{"ok":true,"device":"045e:02ea","version":"3.1.1221","stages":[{"stage":2,"addr":"0x10005000","bytes":122880,"version":"3.1.1221"},{"stage":4,"addr":"0x10023000","bytes":532480,"version":"3.1.152"},{"stage":3,"addr":"0x10023000","bytes":532480,"version":"3.1.1221"}]}';;
flash)
 if [ "$*" = "flash $old --expect 3.1.1221 --confirmed-device 1:123:02ea:5.23.6:stdin-v1" ] && [ "$(cat)" = "$proof" ]; then
   echo '{"ok":false,"error":"The controller changed after confirmation.","fault":{"code":"preflight-refused","controller_state":"untouched"}}'
 else
   echo '{"ok":false,"error":"Unexpected confirmation contract."}'
 fi
 exit 1;;
esac
