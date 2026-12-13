import { useEffect, useState } from "react";

import { api, onDataChanged } from "../api";

/**
 * 全局数据修订号：数据管理页导入/删除/更新成功后自增。
 * 各页只需依赖返回值，就能在数据变化后自动重拉，不必手动刷新或切页。
 */
export function useDataRevision(): number {
  const [revision, setRevision] = useState(0);

  useEffect(() => {
    let alive = true;
    // 启动时对齐一次：之后靠事件增量更新（事件丢失时下次挂载也能纠正）。
    void api
      .dataRevision()
      .then((value) => {
        if (alive) setRevision((cur) => Math.max(cur, value));
      })
      .catch(() => undefined);
    const sub = onDataChanged((payload) => {
      setRevision((cur) => Math.max(cur, payload.revision));
    });
    return () => {
      alive = false;
      void sub.then((off) => off());
    };
  }, []);

  return revision;
}
