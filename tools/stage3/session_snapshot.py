"""BC-44 快照豁免前的封閉形狀檢查；由契約測試核對 SessionPublic 投影。

依 12-12 裁決，不新增 jsonschema 執行期依賴，也不在比較時讀取 schema。
此處只保留 SessionPublic 實際使用的驗證關鍵字；契約變動須同步通過投影測試。
"""

from __future__ import annotations

import math
import re
from datetime import datetime
from typing import Any


SESSION_PUBLIC_SHAPE = {'type': 'object',
 'dependentRequired': {'stale': ['stale_reason'], 'stale_reason': ['stale']},
 'required': ['session_id',
              'profile',
              'com',
              'alias',
              'act_no',
              'device_by_id',
              'platform',
              'profile_source',
              'command_capable',
              'state',
              'last_error',
              'last_error_detail',
              'detached_at',
              'last_ready_at',
              'vtty',
              'attached_real_path',
              'bridge_generation',
              'recovering',
              'interactive_session_id',
              'foreground_busy',
              'fg_cmd_expected_duration_s',
              'console_count',
              'last_state_change_at',
              'last_rx_at',
              'last_tx_at',
              'last_probe_at',
              'reprobe_attempts',
              'next_reprobe_at',
              'reprobe_exhausted',
              'boot_quiet_remaining_s',
              'ready_reconfirm_pending',
              'ready_reconfirm_failed',
              'ready_reconfirm_remaining_s',
              'idle_for_ms',
              'last_rx_age_s',
              'last_tx_age_s',
              'rx_bytes_last_10s',
              'rx_rate_bps',
              'outstanding_commands',
              'activity_classification',
              'released_by',
              'released_at',
              'released_reason',
              'capture',
              'drain_stalled',
              'drain_timeout_epoch',
              'boot_evidence_wait_remaining_s'],
 'additionalProperties': False,
 'properties': {'serial_console': {'type': 'object',
                                   'required': ['transport',
                                                'console_port',
                                                'peer_port',
                                                'connected',
                                                'error'],
                                   'additionalProperties': False,
                                   'properties': {'transport': {'const': 'com0com'},
                                                  'console_port': {'type': 'string'},
                                                  'peer_port': {'type': 'string'},
                                                  'connected': {'type': 'boolean'},
                                                  'error': {'type': ['string', 'null']}}},
                'session_id': {'type': 'string'},
                'profile': {'type': 'string'},
                'com': {'type': 'string'},
                'alias': {'type': ['string', 'null']},
                'act_no': {'type': 'integer'},
                'usb': {'type': 'object',
                        'additionalProperties': False,
                        'required': ['vid_pid', 'instance', 'serial', 'location'],
                        'properties': {'vid_pid': {'type': 'string',
                                                   'pattern': '^[0-9a-fA-F]{4}:[0-9a-fA-F]{4}$'},
                                       'instance': {'type': 'string'},
                                       'serial': {'type': ['string', 'null']},
                                       'location': {'type': ['string', 'null']}}},
                'device_by_id': {'type': ['string', 'null']},
                'platform': {'type': 'string'},
                'profile_source': {'type': 'string',
                                   'enum': ['unknown',
                                            'pin',
                                            'sticky',
                                            'detected',
                                            'fallback',
                                            'yaml-target']},
                'command_capable': {'type': 'boolean'},
                'state': {'type': 'string',
                          'enum': ['DETACHED',
                                   'ATTACHING',
                                   'ATTACHED',
                                   'READY',
                                   'RECOVERING',
                                   'RELEASED',
                                   'FLASHING']},
                'last_error': {'type': ['string', 'null']},
                'last_error_detail': {'type': ['string', 'null']},
                'detached_at': {'type': ['string', 'null'], 'format': 'date-time'},
                'last_ready_at': {'type': ['string', 'null'], 'format': 'date-time'},
                'vtty': {'type': ['string', 'null']},
                'attached_real_path': {'type': ['string', 'null']},
                'bridge_generation': {'type': 'integer'},
                'transport_health': {'type': 'object',
                                     'additionalProperties': False,
                                     'required': ['status',
                                                  'evidence',
                                                  'rx_age_s',
                                                  'tx_wait_s',
                                                  'bridge_generation',
                                                  'busid',
                                                  'corroboration',
                                                  'hint'],
                                     'properties': {'status': {'type': 'string',
                                                               'enum': ['rx_quiet', 'stall_suspected']},
                                                    'evidence': {'type': 'array',
                                                                 'minItems': 1,
                                                                 'uniqueItems': True,
                                                                 'items': {'type': 'string',
                                                                           'enum': ['rx_silence',
                                                                                    'confirmed_tx_without_rx']}},
                                                    'rx_age_s': {'type': 'number', 'minimum': 60},
                                                    'tx_wait_s': {'type': ['number', 'null']},
                                                    'bridge_generation': {'type': 'integer', 'minimum': 1},
                                                    'busid': {'type': ['string', 'null']},
                                                    'corroboration': {'type': 'string',
                                                                      'const': 'not_collected'},
                                                    'hint': {'type': 'string'}}},
                'recovering': {'type': 'boolean'},
                'interactive_session_id': {'type': ['string', 'null'], 'pattern': '^[0-9a-f]{32}$'},
                'foreground_busy': {'type': 'boolean'},
                'fg_cmd_expected_duration_s': {'type': ['number', 'null']},
                'console_count': {'type': 'integer'},
                'last_state_change_at': {'type': ['string', 'null'], 'format': 'date-time'},
                'last_rx_at': {'type': ['string', 'null'], 'format': 'date-time'},
                'last_tx_at': {'type': ['string', 'null'], 'format': 'date-time'},
                'last_probe_at': {'type': ['string', 'null'], 'format': 'date-time'},
                'reprobe_attempts': {'type': 'integer'},
                'next_reprobe_at': {'type': ['number', 'null']},
                'reprobe_exhausted': {'type': 'boolean'},
                'boot_quiet_remaining_s': {'type': ['number', 'null']},
                'ready_reconfirm_pending': {'type': 'boolean'},
                'ready_reconfirm_failed': {'type': 'boolean'},
                'ready_reconfirm_remaining_s': {'type': ['number', 'null']},
                'boot_evidence_wait_remaining_s': {'type': ['number', 'null']},
                'idle_for_ms': {'type': ['integer', 'null']},
                'last_rx_age_s': {'type': ['number', 'null']},
                'last_tx_age_s': {'type': ['number', 'null']},
                'rx_bytes_last_10s': {'type': ['integer', 'null']},
                'rx_rate_bps': {'type': ['integer', 'null']},
                'outstanding_commands': {'type': 'integer'},
                'activity_classification': {'type': 'string',
                                            'enum': ['offline',
                                                     'newly-attached',
                                                     'active',
                                                     'idle-healthy',
                                                     'quiet-suspicious']},
                'released_by': {'type': ['string', 'null']},
                'released_at': {'type': ['string', 'null'], 'format': 'date-time'},
                'released_reason': {'type': ['string', 'number', 'boolean', 'object', 'array', 'null']},
                'capture': {'type': ['object', 'null'],
                            'required': ['capture_id', 'log_path', 'status', 'line_count', 'byte_count'],
                            'properties': {'capture_id': {'type': 'string'},
                                           'log_path': {'type': 'string'},
                                           'status': {'type': 'string'},
                                           'line_count': {'type': 'integer'},
                                           'byte_count': {'type': 'integer'}}},
                'drain_stalled': {'type': 'boolean'},
                'drain_timeout_epoch': {'type': ['integer', 'null']},
                'stale': {'type': 'boolean', 'const': True},
                'stale_reason': {'type': 'string', 'enum': ['actor_unresponsive']},
                'console_port_configured': {'type': 'integer', 'minimum': 1024, 'maximum': 65535},
                'console_port_fallback': {'type': 'boolean'},
                'console_port_endpoint': {'type': ['string', 'null']},
                'console_port_error': {'type': ['string', 'null']},
                'console_endpoint': {'type': ['string', 'null']}}}


def valid_date_time(value: Any) -> bool:
    """接受有時區的 RFC 3339 日期時間，拒絕無法成立的日期與時間。"""
    if not isinstance(value, str) or re.fullmatch(
        r"[0-9]{4}-[0-9]{2}-[0-9]{2}[Tt][0-9]{2}:[0-9]{2}:[0-9]{2}"
        r"(?:\.[0-9]+)?(?:[Zz]|[+-](?:[01][0-9]|2[0-3]):[0-5][0-9])", value,
    ) is None:
        return False
    try:
        # 格式已驗證任意精度的小數秒；只驗年月日時分秒與偏移，避免 3.10／3.12 解析差異。
        whole_seconds = re.sub(r"\.[0-9]+", "", value)
        datetime.fromisoformat(whole_seconds.upper().replace("Z", "+00:00"))
    except ValueError:
        return False
    return True


def _matches(value: Any, spec: dict[str, Any]) -> bool:
    """只執行封閉投影內的約束；不將非法值轉型。"""
    types = spec.get("type", [])
    if isinstance(types, str):
        types = [types]
    number = type(value) in (int, float) and (type(value) is int or math.isfinite(value))
    matches_type = {
        "null": value is None, "boolean": type(value) is bool, "string": isinstance(value, str),
        "integer": number and (type(value) is int or value.is_integer()), "number": number,
        "object": isinstance(value, dict), "array": isinstance(value, list),
    }
    if types and not any(matches_type[t] for t in types):
        return False
    if "enum" in spec and value not in spec["enum"]:
        return False
    if "const" in spec and value != spec["const"]:
        return False
    if number and (("minimum" in spec and value < spec["minimum"])
                   or ("maximum" in spec and value > spec["maximum"])):
        return False
    if isinstance(value, str):
        if "pattern" in spec and re.search(spec["pattern"], value) is None:
            return False
        if spec.get("format") == "date-time" and not valid_date_time(value):
            return False
    if isinstance(value, dict):
        properties = spec.get("properties", {})
        if not set(spec.get("required", [])).issubset(value):
            return False
        if spec.get("additionalProperties") is False and not set(value).issubset(properties):
            return False
        if any(not _matches(v, properties[k]) for k, v in value.items() if k in properties):
            return False
        if any(k in value and not set(deps).issubset(value)
               for k, deps in spec.get("dependentRequired", {}).items()):
            return False
    if isinstance(value, list):
        if len(value) < spec.get("minItems", 0):
            return False
        if spec.get("uniqueItems") and any(v in value[:i] for i, v in enumerate(value)):
            return False
        if "items" in spec and any(not _matches(v, spec["items"]) for v in value):
            return False
    return True


def valid_session_snapshot(value: Any) -> bool:
    """只有符合 session.list 單列契約的原始快照才可吸收 BC-44 差異。"""
    return _matches(value, SESSION_PUBLIC_SHAPE)
