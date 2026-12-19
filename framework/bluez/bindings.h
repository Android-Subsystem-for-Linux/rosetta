#pragma once

// clang-format off
// BlueZ headers rely on `gatt-db.h` being included before `gatt-client.h` / `gatt-server.h`.
#include <bluetooth/bluetooth.h>
#include <bluetooth/l2cap.h>
#include <bluetooth/uuid.h>
#include <reactor_io.h>
#include <src/shared/att.h>
#include <src/shared/gatt-db.h>
#include <src/shared/gatt-server.h>
#include <src/shared/gatt-client.h>
#include <src/shared/queue.h>
// clang-format on
