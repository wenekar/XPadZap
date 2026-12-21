#!/bin/sh
# A stand-in engine for the window tests: one Series pad; `version` fails the first FAKE_FAILS times (counted in $FAKE_DIR/n), then answers.
D="${FAKE_DIR:-/tmp}"
case "$1" in
status)
 echo '{"version":"0.2.0","protocol":2,"devices":[{"bus":1,"address":123,"vid":"045e","pid":"0b12","firmware":"5.23","name":"Xbox Series X|S controller (model 1914)","code":"MERL","level":"limited","readable":true,"driver_missing":false,"downgrade":false,"offers":[{"file":"MERL_045E_0B12_v_5_23_6_0_h_jC-y7nRWRtQCHQCyi2rv6xtQpgikM6JG0r6lYE3A5pM=.bin","version":"5.23.6","direction":"same","downloaded":true,"corrupt":false}]}],"usb_error":"","flash_enabled":false,"interrupted":null,"fw_dir":"/tmp/fw"}';;
version)
 [ "$*" = 'version --device 1:123:045e:0b12:5.23' ] || exit 2
 n=$(cat "$D/n" 2>/dev/null || echo 0); n=$((n+1)); echo $n > "$D/n"; date +%s.%N >> "$D/times"
 sleep 1
 if [ "$n" -le "${FAKE_FAILS:-0}" ]; then echo '{"ok":false,"error":"no answer yet","restored":true}'; exit 1; else echo '{"ok":true,"version":"5.23.6","code":"MERL","parts":[{"stage":2,"version":"5.23.6"},{"stage":4,"version":"5.23.330"},{"stage":3,"version":"5.23.6"}],"unfinished":false,"restored":true,"bus":1,"address":123}'; fi;;
esac
