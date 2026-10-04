package com.github.rosetta.annotations

/**
 * 为抽象 Service 基类生成固定数量的独立进程组件和查找表。
 * 注解与处理器分属两个模块；组件类及 manifest 条目由同一次处理生成。
 */
@Target(AnnotationTarget.CLASS)
@Retention(AnnotationRetention.SOURCE)
annotation class RosettaProcess(
    val count: Int,
    /** 进程名前缀，如 `worker` 对应 `:worker0`、`:worker1`。 */
    val name: String,
    /** 独立 isolated UID,不继承应用权限。 */
    val isolated: Boolean = false,
)
