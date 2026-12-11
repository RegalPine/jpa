/*
 * Plugin —— MemoryWorkload 多 ClassLoader 臂的被重复定义类。
 *
 * 为什么单独成一个顶层类：ByteArrayLoader 需要从磁盘读**独立的一份 .class 字节**
 * 并在 N 个 loader 里各 defineClass 一次，才能造出「同名不同类」的事实
 * （嵌套类会带上外部类的 NestMembers 属性，JDK 8/21 行为不一致，反而污染这一臂）。
 *
 * 字段设计（每个 Plugin 实例恰好提供 2 条引用边）：
 *   payload —— Object[100]，让每个 ClassLoader 都成为一大块保留量的支配点；
 *   owner   —— 反向指回定义它的 loader，形成「实例 → loader → 实例」的跨代引用，
 *              用于验证引用路径查询不会把 ClassLoader 链误当成普通对象链。
 *
 * 许可：BSD-3-Clause（随仓库 LICENSE）。来源 self-generated。
 */
public class Plugin {

    /** 保留量载体：100 个槽位，构造时填 String，确保 loader 有可核对的独占子树。 */
    public Object[] payload;

    /** 反向引用到定义者（ClassLoader 实例），制造跨 ClassLoader 的引用路径。 */
    public Object owner;

    /** 判别字段：让 instance dump 的字段类型覆盖 int 与 reference 两类。 */
    public int index;

    /** 无参构造：`Class.newInstance()` 在 JDK 8/21 都可用（默认构造不随编译期变化）。 */
    public Plugin() {
        this.index = -1;
    }
}
