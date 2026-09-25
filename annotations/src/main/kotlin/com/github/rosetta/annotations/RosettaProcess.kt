package com.github.rosetta.annotations

/**
 * 占位 service 数量子类化(ADR-0020;红线 10;INV-24)。
 *
 * 本注解独立于处理器模块(annotations/ 与 ksp/ 分离):消费方
 * (services)与生成方(ksp/ 处理器)共同依赖本模块,处理器直接引用
 * 本类——注解与参数是生成契约的单一事实源。
 *
 * Android 约束:一个 manifest <service> 条目只绑一个进程实例——N 个
 * 并发空壳必须 N 个条目 N 个进程名(Chrome/Gecko 同款)。标注于抽象
 * 基类(如 WorkerService),KSP 生成一个文件(标识符全部派生,零
 * 硬编码名字):object `<X>Group`(X = 基类简单名无脑拼 Group 后缀),
 * 内嵌:
 *   - 占位子类 `Process0…Process{count-1}`(空类 extends X);
 *   - 查找面(Count / of(i);of = 每子类一行的 when 全量分支,
 *     编译期绑定零反射);
 *   - manifest 注册块(条目名 = 二进制名 `<X>Group$ProcessN`;进程名
 *     `:<name>0…N-1`,specialUse FGS)。
 * manifest 占位条目只由生成器产出,禁止手写或手工增删。
 */
@Target(AnnotationTarget.CLASS)
@Retention(AnnotationRetention.SOURCE)
annotation class RosettaProcess(
    val count: Int,
    /** 进程名前缀(`:<name>0…N-1`;如 "worker" → :worker0…)。 */
    val name: String,
)
