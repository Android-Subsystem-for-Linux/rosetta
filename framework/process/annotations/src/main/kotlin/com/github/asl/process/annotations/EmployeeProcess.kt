package com.github.asl.process.annotations

/**
 * 为可继承的 Service 基类生成固定数量的独立进程组件和查找表。
 * 注解与处理器分属两个模块；组件类及 manifest 条目由同一次处理生成。
 */
@Target(AnnotationTarget.CLASS)
@Retention(AnnotationRetention.SOURCE)
annotation class EmployeeProcess(
    val count: Int,
    /** 进程名前缀，如 `employee` 对应 `:employee0`、`:employee1`。 */
    val name: String,
)
