#!/bin/sh
# Second stand-in engine: FAKE_MODE=unreadable -> a controller that XPadZap may not open (no USB permission yet); FAKE_MODE=broken -> prints garbage.
case "$FAKE_MODE" in
broken) echo "this is not json"; exit 3;;
esac
case "$1" in
status)
 echo '{"version":"0.2.0","protocol":2,"devices":[{"bus":1,"address":7,"vid":"045e","pid":"0b12","firmware":"5.23","name":"Xbox Series X|S controller (model 1914)","code":"MERL","level":"limited","readable":false,"driver_missing":'${FAKE_NODRV:-false}',"downgrade":false,"offers":[]}],"usb_error":"","flash_enabled":true,"interrupted":null,"fw_dir":"/tmp/fw"}';;
esac
